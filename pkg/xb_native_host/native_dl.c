/* SPDX-License-Identifier: MIT
 * MIT-licensed C11 dynamic addon loader and C-ABI vtable invoker for
 * xb_native_host. Matches the `HostHandle` / `AddonVtable` layout from
 * `beichen-native-abi` (ABI version 1).
 */
// Reentrancy: host calls invoked from inside addon callbacks can themselves
// trigger nested addon callbacks, so both the trampoline response buffers and
// the direct-invocation response buffers live in bounded thread-local depth
// stacks freed on thread exit. Outer response bytes are never clobbered by
// inner calls, and no shared global fallback buffer is used.

#if defined(_WIN32)
#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#include <windows.h>
#else
#include <dlfcn.h>
#include <pthread.h>
#endif
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#if defined(_WIN32) && defined(_MSC_VER) && !defined(__clang__)
#define XB_NAT_TLS __declspec(thread)
#else
#define XB_NAT_TLS _Thread_local
#endif

#define XB_NAT_ABI_VERSION 1u
#define XB_NAT_MAX_DEPTH 8u
#define XB_NAT_NAME_MAX 128u
#define XB_NAT_MAX_ADDON_NAME_LEN 4096u
#define XB_NAT_MAX_RESP_BYTES (4u * 1024u * 1024u)
#define XB_NAT_RESP_RETAIN_CAP (64u * 1024u)

#define XB_NAT_MAX_LIBS 1024u
#define XB_NAT_MAX_SLOTS 1024u

/* Opaque 64-bit handle layout (0 is always invalid):
 *   bits [63..48]: magic tag (0x584Eu = "XN")
 *   bits [47..40]: handle kind (0x01u = lib, 0x02u = slot)
 *   bits [39..16]: generation (24-bit, non-zero: 1..0xFFFFFFu)
 *   bits [15..0]:  table index (0..max-1)
 */
#define XB_NAT_HANDLE_MAGIC 0x584Eu
#define XB_NAT_KIND_LIB 0x01u
#define XB_NAT_KIND_SLOT 0x02u
#define XB_NAT_GEN_MASK 0xFFFFFFu
#define XB_NAT_IDX_MASK 0xFFFFu

// ---------------------------------------------------------------------------
// Blood @c_fn entrypoints defined by dispatch.blood / events.blood
// ---------------------------------------------------------------------------

#if defined(_WIN32)
extern int32_t xb_nat_host_trampoline_c(
    uint64_t host_ctx,
    uint32_t op,
    const uint8_t *req_ptr,
    size_t req_len);

extern int32_t xb_nat_dispatch_envelope_c(uint64_t env_box);
#else
__attribute__((weak))
extern int32_t xb_nat_host_trampoline_c(
    uint64_t host_ctx,
    uint32_t op,
    const uint8_t *req_ptr,
    size_t req_len);

__attribute__((weak))
extern int32_t xb_nat_dispatch_envelope_c(uint64_t env_box);
#endif

// ---------------------------------------------------------------------------
// C-ABI types (must match xb_native_abi.HostHandle / AddonVtable)
// ---------------------------------------------------------------------------

typedef void (*WriteBytesFn)(void *ctx, const uint8_t *data, size_t len);

typedef int32_t (*HostCallFn)(
    void *host_ctx,
    uint32_t op,
    const uint8_t *req_ptr,
    size_t req_len,
    WriteBytesFn resp_cb,
    void *resp_ctx);

typedef struct HostHandle {
    void *ctx;
    HostCallFn call;
} HostHandle;

typedef int32_t (*AddonOnEnableFn)(void *addon_ctx, HostHandle host);
typedef void (*AddonOnDisableFn)(void *addon_ctx, HostHandle host);
typedef void (*AddonOnTickFn)(void *addon_ctx, HostHandle host, uint64_t tick);
typedef int32_t (*AddonOnEventFn)(
    void *addon_ctx,
    HostHandle host,
    uint32_t kind,
    const uint8_t *payload,
    size_t len,
    WriteBytesFn resp_cb,
    void *resp_ctx);
typedef int32_t (*AddonOnCommandFn)(
    void *addon_ctx,
    HostHandle host,
    const uint8_t *req,
    size_t len,
    WriteBytesFn resp_cb,
    void *resp_ctx);
typedef int32_t (*AddonOnTabCompleteFn)(
    void *addon_ctx,
    HostHandle host,
    const uint8_t *req,
    size_t len,
    WriteBytesFn resp_cb,
    void *resp_ctx);
typedef uint64_t (*AddonListenedEventsFn)(void *addon_ctx);
typedef uint8_t (*AddonOwnsCommandFn)(void *addon_ctx, const uint8_t *label, size_t len);
typedef void (*AddonDestroyFn)(void *addon_ctx);

typedef struct AddonVtable {
    uint32_t abi_version;
    void *addon_ctx;
    const uint8_t *name_ptr;
    size_t name_len;
    AddonOnEnableFn on_enable;
    AddonOnDisableFn on_disable;
    AddonOnTickFn on_tick;
    AddonOnEventFn on_event;
    AddonOnCommandFn on_command;
    AddonOnTabCompleteFn on_tab_complete;
    AddonListenedEventsFn listened_events;
    AddonOwnsCommandFn owns_command;
    AddonDestroyFn destroy;
} AddonVtable;

typedef int32_t (*AddonInitFn)(
    HostHandle host,
    const uint8_t *cfg_ptr,
    size_t cfg_len,
    AddonVtable *out_vtable);

#if defined(UINTPTR_MAX) && UINTPTR_MAX == 0xFFFFFFFFFFFFFFFFULL
_Static_assert(sizeof(void *) == 8u, "HostHandle/AddonVtable ABI v1 requires 64-bit pointers");
_Static_assert(sizeof(HostHandle) == 16u, "HostHandle must be 16 bytes");
_Static_assert(sizeof(AddonVtable) == 104u, "AddonVtable must be 104 bytes");
_Static_assert(offsetof(AddonVtable, abi_version) == 0u, "abi_version offset");
_Static_assert(offsetof(AddonVtable, addon_ctx) == 8u, "addon_ctx offset");
_Static_assert(offsetof(AddonVtable, name_ptr) == 16u, "name_ptr offset");
_Static_assert(offsetof(AddonVtable, name_len) == 24u, "name_len offset");
_Static_assert(offsetof(AddonVtable, on_enable) == 32u, "on_enable offset");
_Static_assert(offsetof(AddonVtable, on_disable) == 40u, "on_disable offset");
_Static_assert(offsetof(AddonVtable, on_tick) == 48u, "on_tick offset");
_Static_assert(offsetof(AddonVtable, on_event) == 56u, "on_event offset");
_Static_assert(offsetof(AddonVtable, on_command) == 64u, "on_command offset");
_Static_assert(offsetof(AddonVtable, on_tab_complete) == 72u, "on_tab_complete offset");
_Static_assert(offsetof(AddonVtable, listened_events) == 80u, "listened_events offset");
_Static_assert(offsetof(AddonVtable, owns_command) == 88u, "owns_command offset");
_Static_assert(offsetof(AddonVtable, destroy) == 96u, "destroy offset");
#else
_Static_assert(
    offsetof(AddonVtable, destroy) + sizeof(AddonDestroyFn) <= sizeof(AddonVtable),
    "AddonVtable layout bounds");
#endif

// ---------------------------------------------------------------------------
// Opaque handle registry state (libs + addon slots)
// ---------------------------------------------------------------------------

enum {
    XB_NAT_ENTRY_FREE = 0u,
    XB_NAT_ENTRY_ACTIVE = 1u,
    XB_NAT_ENTRY_TEARING_DOWN = 2u
};

typedef struct XbNatLibEntry {
    uint32_t generation;
    uint8_t state;
    bool closing;
    uint32_t refs;
    void *raw_handle;
} XbNatLibEntry;

typedef struct XbNatSlotObj {
    uint64_t lib_handle;
    uint32_t lib_idx;
    uint32_t lib_gen;
    size_t vt_size;
    AddonVtable vt;
    char name[XB_NAT_NAME_MAX];
} XbNatSlotObj;

typedef struct XbNatSlotEntry {
    uint32_t generation;
    uint8_t state;
    bool closing;
    uint32_t refs;
    XbNatSlotObj *obj;
} XbNatSlotEntry;

#if defined(_WIN32)
static SRWLOCK g_lock = SRWLOCK_INIT;
static void xb_lock(void) { AcquireSRWLockExclusive(&g_lock); }
static void xb_unlock(void) { ReleaseSRWLockExclusive(&g_lock); }
#else
static pthread_mutex_t g_lock = PTHREAD_MUTEX_INITIALIZER;
static void xb_lock(void) { (void)pthread_mutex_lock(&g_lock); }
static void xb_unlock(void) { (void)pthread_mutex_unlock(&g_lock); }
#endif

static XbNatLibEntry g_libs[XB_NAT_MAX_LIBS];
static XbNatSlotEntry g_slots[XB_NAT_MAX_SLOTS];

// ---------------------------------------------------------------------------
// Thread-local state (owned per-thread buffers freed on thread exit)
// ---------------------------------------------------------------------------

typedef struct XbNatRespBuf {
    uint8_t *buf;
    size_t len;
    size_t cap;
    bool failed;
} XbNatRespBuf;

typedef struct XbNatTlsState {
    XbNatRespBuf host_frames[XB_NAT_MAX_DEPTH];
    uint32_t host_depth;
    XbNatRespBuf direct_frames[XB_NAT_MAX_DEPTH];
    uint32_t direct_depth;
    uint32_t last_direct_idx;
    bool has_last_direct;
    XbNatRespBuf orphan_trampoline_resp;
} XbNatTlsState;

static XB_NAT_TLS char g_last_error[512] = { 0 };

static const uint8_t g_empty_byte[1] = { 0u };

static void xb_resp_free_buf(XbNatRespBuf *b) {
    if (!b) {
        return;
    }
    free(b->buf);
    b->buf = NULL;
    b->len = 0u;
    b->cap = 0u;
    b->failed = false;
}

static void xb_resp_reset_for_reuse(XbNatRespBuf *b) {
    if (!b) {
        return;
    }
    if (b->cap > XB_NAT_RESP_RETAIN_CAP) {
        xb_resp_free_buf(b);
    } else {
        b->len = 0u;
        b->failed = false;
    }
}

static void xb_tls_free_state(XbNatTlsState *tls) {
    if (!tls) {
        return;
    }
    for (uint32_t i = 0u; i < XB_NAT_MAX_DEPTH; i++) {
        xb_resp_free_buf(&tls->host_frames[i]);
        xb_resp_free_buf(&tls->direct_frames[i]);
    }
    xb_resp_free_buf(&tls->orphan_trampoline_resp);
    free(tls);
}

#if defined(_WIN32)
static INIT_ONCE g_tls_once = INIT_ONCE_STATIC_INIT;
static DWORD g_fls_index = FLS_OUT_OF_INDEXES;
static bool g_tls_ready = false;

static VOID WINAPI xb_tls_destructor(PVOID ptr) {
    xb_tls_free_state((XbNatTlsState *)ptr);
}

static BOOL CALLBACK xb_tls_init_win32(PINIT_ONCE once, PVOID param, PVOID *ctx) {
    (void)once;
    (void)param;
    (void)ctx;
    DWORD idx = FlsAlloc(xb_tls_destructor);
    if (idx != FLS_OUT_OF_INDEXES) {
        g_fls_index = idx;
        g_tls_ready = true;
    }
    return TRUE;
}

static XbNatTlsState *xb_tls_get(bool create) {
    InitOnceExecuteOnce(&g_tls_once, xb_tls_init_win32, NULL, NULL);
    if (!g_tls_ready) {
        return NULL;
    }
    XbNatTlsState *tls = (XbNatTlsState *)FlsGetValue(g_fls_index);
    if (tls || !create) {
        return tls;
    }
    tls = (XbNatTlsState *)calloc(1u, sizeof(XbNatTlsState));
    if (!tls) {
        return NULL;
    }
    if (!FlsSetValue(g_fls_index, tls)) {
        free(tls);
        return NULL;
    }
    return tls;
}
#else
static pthread_once_t g_tls_once = PTHREAD_ONCE_INIT;
static pthread_key_t g_tls_key;
static bool g_tls_ready = false;

static void xb_tls_destructor(void *ptr) {
    xb_tls_free_state((XbNatTlsState *)ptr);
}

static void xb_tls_init_posix(void) {
    if (pthread_key_create(&g_tls_key, xb_tls_destructor) == 0) {
        g_tls_ready = true;
    }
}

static XbNatTlsState *xb_tls_get(bool create) {
    (void)pthread_once(&g_tls_once, xb_tls_init_posix);
    if (!g_tls_ready) {
        return NULL;
    }
    XbNatTlsState *tls = (XbNatTlsState *)pthread_getspecific(g_tls_key);
    if (tls || !create) {
        return tls;
    }
    tls = (XbNatTlsState *)calloc(1u, sizeof(XbNatTlsState));
    if (!tls) {
        return NULL;
    }
    if (pthread_setspecific(g_tls_key, tls) != 0) {
        free(tls);
        return NULL;
    }
    return tls;
}
#endif

static void xb_clear_last_direct(void) {
    XbNatTlsState *tls = xb_tls_get(false);
    if (tls) {
        tls->has_last_direct = false;
    }
}

// ---------------------------------------------------------------------------
// Opaque handle helpers & vtable validation
// ---------------------------------------------------------------------------

static uint32_t xb_nat_next_gen(uint32_t cur) {
    uint32_t next = (cur + 1u) & XB_NAT_GEN_MASK;
    return (next == 0u) ? 1u : next;
}

static uint64_t xb_nat_make_handle(uint32_t kind, uint32_t gen, uint32_t idx) {
    return ((uint64_t)XB_NAT_HANDLE_MAGIC << 48)
         | ((uint64_t)(kind & 0xFFu) << 40)
         | ((uint64_t)(gen & XB_NAT_GEN_MASK) << 16)
         | (uint64_t)(idx & XB_NAT_IDX_MASK);
}

static bool xb_nat_parse_handle(
    uint64_t handle,
    uint32_t expected_kind,
    uint32_t max_entries,
    uint32_t *out_idx,
    uint32_t *out_gen) {
    if (handle == 0u) {
        return false;
    }
    uint32_t magic = (uint32_t)((handle >> 48) & 0xFFFFu);
    uint32_t kind = (uint32_t)((handle >> 40) & 0xFFu);
    uint32_t gen = (uint32_t)((handle >> 16) & XB_NAT_GEN_MASK);
    uint32_t idx = (uint32_t)(handle & XB_NAT_IDX_MASK);
    if (magic != XB_NAT_HANDLE_MAGIC || kind != expected_kind || gen == 0u || idx >= max_entries) {
        return false;
    }
    *out_idx = idx;
    *out_gen = gen;
    return true;
}

static bool xb_nat_validate_vtable(
    const AddonVtable *vt,
    size_t vt_size,
    char *err_buf,
    size_t err_cap) {
    if (!vt) {
        if (err_buf && err_cap > 0u) {
            snprintf(err_buf, err_cap, "null addon vtable");
        }
        return false;
    }
    if (vt_size != sizeof(AddonVtable) ||
        vt_size < offsetof(AddonVtable, destroy) + sizeof(AddonDestroyFn)) {
        if (err_buf && err_cap > 0u) {
            snprintf(err_buf, err_cap, "addon vtable size mismatch: got=%llu, expected=%llu",
                     (unsigned long long)vt_size, (unsigned long long)sizeof(AddonVtable));
        }
        return false;
    }
    if (vt->abi_version != XB_NAT_ABI_VERSION) {
        if (err_buf && err_cap > 0u) {
            snprintf(err_buf, err_cap,
                     "ABI version mismatch: addon=%u, host=%u",
                     (unsigned)vt->abi_version, (unsigned)XB_NAT_ABI_VERSION);
        }
        return false;
    }
    if (vt->name_len > 0u && !vt->name_ptr) {
        if (err_buf && err_cap > 0u) {
            snprintf(err_buf, err_cap, "addon vtable has null name pointer with non-zero length");
        }
        return false;
    }
    if (vt->name_len > XB_NAT_MAX_ADDON_NAME_LEN) {
        if (err_buf && err_cap > 0u) {
            snprintf(err_buf, err_cap, "addon vtable name length exceeds bound");
        }
        return false;
    }
    return true;
}

static bool xb_nat_slot_vt_valid(const XbNatSlotObj *obj) {
    if (!obj) {
        return false;
    }
    return obj->vt_size == sizeof(AddonVtable) &&
           obj->vt_size >= offsetof(AddonVtable, destroy) + sizeof(AddonDestroyFn) &&
           obj->vt.abi_version == XB_NAT_ABI_VERSION;
}

int32_t c_host_call_trampoline(
    void *host_ctx,
    uint32_t op,
    const uint8_t *req_ptr,
    size_t req_len,
    WriteBytesFn resp_cb,
    void *resp_ctx);

static void xb_clear_error(void) {
    g_last_error[0] = '\0';
}

static void xb_set_error(const char *msg) {
    snprintf(g_last_error, sizeof(g_last_error), "%s",
             (msg && msg[0] != '\0') ? msg : "unknown native loader error");
}

#if defined(_WIN32)
static void xb_set_win32_error(const char *prefix, DWORD err) {
    char sys_msg[320];
    sys_msg[0] = '\0';
    DWORD n = FormatMessageA(
        FORMAT_MESSAGE_FROM_SYSTEM | FORMAT_MESSAGE_IGNORE_INSERTS,
        NULL,
        err,
        MAKELANGID(LANG_NEUTRAL, SUBLANG_DEFAULT),
        sys_msg,
        (DWORD)sizeof(sys_msg),
        NULL);
    while (n > 0u && (sys_msg[n - 1u] == '\r' || sys_msg[n - 1u] == '\n' ||
                      sys_msg[n - 1u] == ' ' || sys_msg[n - 1u] == '\t')) {
        sys_msg[--n] = '\0';
    }
    if (n > 0u) {
        snprintf(g_last_error, sizeof(g_last_error), "%s: %s (win32=%lu)",
                 prefix, sys_msg, (unsigned long)err);
    } else {
        snprintf(g_last_error, sizeof(g_last_error), "%s (win32=%lu)",
                 prefix, (unsigned long)err);
    }
}

static wchar_t *xb_utf8_to_wide(const char *path, DWORD *out_err) {
    int wlen = MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, path, -1, NULL, 0);
    if (wlen <= 0) {
        if (out_err) {
            *out_err = GetLastError();
        }
        return NULL;
    }
    wchar_t *wbuf = (wchar_t *)malloc((size_t)wlen * sizeof(wchar_t));
    if (!wbuf) {
        if (out_err) {
            *out_err = ERROR_NOT_ENOUGH_MEMORY;
        }
        return NULL;
    }
    int conv = MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, path, -1, wbuf, wlen);
    if (conv <= 0) {
        if (out_err) {
            *out_err = GetLastError();
        }
        free(wbuf);
        return NULL;
    }
    for (int i = 0; i < wlen; i++) {
        if (wbuf[i] == L'/') {
            wbuf[i] = L'\\';
        }
    }
    return wbuf;
}

static bool xb_is_abs_wide_path(const wchar_t *wpath) {
    if (!wpath || wpath[0] == L'\0') {
        return false;
    }
    if (((wpath[0] >= L'A' && wpath[0] <= L'Z') || (wpath[0] >= L'a' && wpath[0] <= L'z')) &&
        wpath[1] == L':' && wpath[2] == L'\\') {
        return true;
    }
    return wpath[0] == L'\\' && wpath[1] == L'\\';
}
#endif

static int xb_resp_assign(
    XbNatRespBuf *b,
    const uint8_t *data,
    size_t len,
    const char **out_err) {
    if (!b) {
        if (out_err) {
            *out_err = "null response buffer";
        }
        return 0;
    }
    if (len == 0u) {
        b->len = 0u;
        b->failed = false;
        return 1;
    }
    if (!data) {
        b->len = 0u;
        b->failed = true;
        if (out_err) {
            *out_err = "null response buffer with non-zero length";
        }
        return 0;
    }
    if (len > XB_NAT_MAX_RESP_BYTES) {
        b->len = 0u;
        b->failed = true;
        if (out_err) {
            *out_err = "response exceeds maximum allowed size";
        }
        return 0;
    }
    if (len > b->cap) {
        size_t ncap = len < 64u ? 64u : len;
        uint8_t *nb = (uint8_t *)realloc(b->buf, ncap);
        if (!nb) {
            b->len = 0u;
            b->failed = true;
            if (out_err) {
                *out_err = "out of memory storing response";
            }
            return 0;
        }
        b->buf = nb;
        b->cap = ncap;
    }
    memmove(b->buf, data, len);
    b->len = len;
    b->failed = false;
    return 1;
}

static void xb_capture_write(void *ctx, const uint8_t *data, size_t len) {
    XbNatRespBuf *b = (XbNatRespBuf *)ctx;
    if (!b) {
        return;
    }
    const char *err = NULL;
    if (!xb_resp_assign(b, data, len, &err)) {
        xb_set_error(err ? err : "failed storing addon response");
    }
}

static XbNatRespBuf *xb_push_direct_frame(XbNatTlsState *tls, uint32_t *out_idx) {
    if (!tls || tls->direct_depth >= XB_NAT_MAX_DEPTH) {
        if (tls) {
            tls->has_last_direct = false;
        }
        xb_set_error("direct addon call reentrancy depth exceeded");
        return NULL;
    }
    uint32_t idx = tls->direct_depth;
    XbNatRespBuf *frame = &tls->direct_frames[idx];
    xb_resp_reset_for_reuse(frame);
    tls->direct_depth = idx + 1u;
    if (out_idx) {
        *out_idx = idx;
    }
    return frame;
}

static void xb_pop_direct_frame(XbNatTlsState *tls, uint32_t idx) {
    if (!tls || idx >= XB_NAT_MAX_DEPTH) {
        return;
    }
    tls->direct_depth = idx;
    tls->last_direct_idx = idx;
    tls->has_last_direct = true;
}

static HostHandle xb_make_host(uint64_t host_ctx) {
    HostHandle host;
    host.ctx = (void *)(uintptr_t)host_ctx;
    host.call = c_host_call_trampoline;
    return host;
}

// ---------------------------------------------------------------------------
// OS library open/close helpers & lifetime management
// ---------------------------------------------------------------------------

static void *xb_nat_os_open(const char *path) {
#if defined(_WIN32)
    DWORD werr = 0u;
    wchar_t *wpath = xb_utf8_to_wide(path, &werr);
    if (!wpath) {
        xb_set_win32_error("invalid UTF-8 addon path", werr);
        return NULL;
    }
    HMODULE h = xb_is_abs_wide_path(wpath)
        ? LoadLibraryExW(
              wpath,
              NULL,
              LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS)
        : LoadLibraryW(wpath);
    if (!h) {
        DWORD lerr = GetLastError();
        free(wpath);
        xb_set_win32_error("LoadLibraryW failed", lerr);
        return NULL;
    }
    free(wpath);
    return (void *)h;
#else
    dlerror();
    void *h = dlopen(path, RTLD_NOW | RTLD_LOCAL);
    if (!h) {
        const char *err = dlerror();
        xb_set_error(err ? err : "dlopen failed");
        return NULL;
    }
    return h;
#endif
}

static int32_t xb_nat_os_close(void *raw) {
    if (!raw) {
        return 0;
    }
#if defined(_WIN32)
    if (!FreeLibrary((HMODULE)raw)) {
        xb_set_win32_error("FreeLibrary failed", GetLastError());
        return -1;
    }
    return 0;
#else
    dlerror();
    int rc = dlclose(raw);
    if (rc != 0) {
        const char *err = dlerror();
        xb_set_error(err ? err : "dlclose failed");
    }
    return (int32_t)rc;
#endif
}

static uint64_t xb_nat_lib_insert(void *raw_handle) {
    uint64_t handle = 0u;
    xb_lock();
    for (uint32_t i = 0u; i < XB_NAT_MAX_LIBS; i++) {
        if (g_libs[i].state == XB_NAT_ENTRY_FREE) {
            uint32_t gen = xb_nat_next_gen(g_libs[i].generation);
            g_libs[i].generation = gen;
            g_libs[i].state = XB_NAT_ENTRY_ACTIVE;
            g_libs[i].closing = false;
            g_libs[i].refs = 0u;
            g_libs[i].raw_handle = raw_handle;
            handle = xb_nat_make_handle(XB_NAT_KIND_LIB, gen, i);
            break;
        }
    }
    xb_unlock();
    return handle;
}

static bool xb_nat_lib_acquire(
    uint64_t handle,
    uint32_t *out_idx,
    uint32_t *out_gen,
    void **out_raw) {
    uint32_t idx = 0u;
    uint32_t gen = 0u;
    if (!xb_nat_parse_handle(handle, XB_NAT_KIND_LIB, XB_NAT_MAX_LIBS, &idx, &gen)) {
        return false;
    }
    bool ok = false;
    void *raw = NULL;
    xb_lock();
    XbNatLibEntry *e = &g_libs[idx];
    if (e->state == XB_NAT_ENTRY_ACTIVE &&
        e->generation == gen &&
        !e->closing &&
        e->raw_handle != NULL &&
        e->refs < UINT32_MAX) {
        e->refs += 1u;
        raw = e->raw_handle;
        ok = true;
    }
    xb_unlock();
    if (ok) {
        *out_idx = idx;
        *out_gen = gen;
        *out_raw = raw;
    }
    return ok;
}

static void xb_nat_lib_release(
    uint32_t idx,
    uint32_t gen,
    bool mark_closing,
    int32_t *out_close_rc) {
    void *raw_to_close = NULL;
    xb_lock();
    if (idx < XB_NAT_MAX_LIBS &&
        g_libs[idx].generation == gen &&
        g_libs[idx].state == XB_NAT_ENTRY_ACTIVE) {
        if (mark_closing) {
            g_libs[idx].closing = true;
        }
        if (g_libs[idx].refs > 0u) {
            g_libs[idx].refs -= 1u;
        }
        if (g_libs[idx].closing && g_libs[idx].refs == 0u) {
            g_libs[idx].state = XB_NAT_ENTRY_TEARING_DOWN;
            raw_to_close = g_libs[idx].raw_handle;
            g_libs[idx].raw_handle = NULL;
        }
    }
    xb_unlock();
    int32_t close_rc = 0;
    if (raw_to_close) {
        char saved_err[sizeof(g_last_error)];
        bool had_err = (g_last_error[0] != '\0');
        if (had_err) {
            memcpy(saved_err, g_last_error, sizeof(saved_err));
        }
        close_rc = xb_nat_os_close(raw_to_close);
        if (had_err) {
            memcpy(g_last_error, saved_err, sizeof(g_last_error));
        }
        xb_lock();
        g_libs[idx].closing = false;
        g_libs[idx].refs = 0u;
        g_libs[idx].state = XB_NAT_ENTRY_FREE;
        g_libs[idx].generation = xb_nat_next_gen(g_libs[idx].generation);
        xb_unlock();
    }
    if (out_close_rc) {
        *out_close_rc = close_rc;
    }
}

static bool xb_nat_slot_acquire(
    uint64_t handle,
    uint32_t *out_idx,
    uint32_t *out_gen,
    XbNatSlotObj **out_obj) {
    uint32_t idx = 0u;
    uint32_t gen = 0u;
    if (!xb_nat_parse_handle(handle, XB_NAT_KIND_SLOT, XB_NAT_MAX_SLOTS, &idx, &gen)) {
        return false;
    }
    bool ok = false;
    XbNatSlotObj *obj = NULL;
    xb_lock();
    XbNatSlotEntry *e = &g_slots[idx];
    if (e->state == XB_NAT_ENTRY_ACTIVE &&
        e->generation == gen &&
        !e->closing &&
        e->obj != NULL &&
        e->refs < UINT32_MAX) {
        e->refs += 1u;
        obj = e->obj;
        ok = true;
    }
    xb_unlock();
    if (ok) {
        *out_idx = idx;
        *out_gen = gen;
        *out_obj = obj;
    }
    return ok;
}

static int32_t xb_nat_slot_teardown(uint32_t idx, uint32_t gen, XbNatSlotObj *obj) {
    (void)gen;
    int32_t close_rc = 0;
    if (obj) {
        if (xb_nat_slot_vt_valid(obj) && obj->vt.destroy) {
            obj->vt.destroy(obj->vt.addon_ctx);
        }
        uint64_t lib_handle = obj->lib_handle;
        uint32_t lib_idx = obj->lib_idx;
        uint32_t lib_gen = obj->lib_gen;
        free(obj);
        if (lib_handle != 0u) {
            xb_nat_lib_release(lib_idx, lib_gen, true, &close_rc);
        }
    }
    xb_lock();
    g_slots[idx].closing = false;
    g_slots[idx].refs = 0u;
    g_slots[idx].obj = NULL;
    g_slots[idx].state = XB_NAT_ENTRY_FREE;
    g_slots[idx].generation = xb_nat_next_gen(g_slots[idx].generation);
    xb_unlock();
    return close_rc;
}

static void xb_nat_slot_release(uint32_t idx, uint32_t gen) {
    XbNatSlotObj *to_destroy = NULL;
    xb_lock();
    if (idx < XB_NAT_MAX_SLOTS &&
        g_slots[idx].generation == gen &&
        g_slots[idx].state == XB_NAT_ENTRY_ACTIVE) {
        if (g_slots[idx].refs > 0u) {
            g_slots[idx].refs -= 1u;
        }
        if (g_slots[idx].closing && g_slots[idx].refs == 0u) {
            g_slots[idx].state = XB_NAT_ENTRY_TEARING_DOWN;
            to_destroy = g_slots[idx].obj;
            g_slots[idx].obj = NULL;
        }
    }
    xb_unlock();
    if (to_destroy) {
        char saved_err[sizeof(g_last_error)];
        bool had_err = (g_last_error[0] != '\0');
        if (had_err) {
            memcpy(saved_err, g_last_error, sizeof(saved_err));
        }
        (void)xb_nat_slot_teardown(idx, gen, to_destroy);
        if (had_err) {
            memcpy(g_last_error, saved_err, sizeof(g_last_error));
        }
    }
}

// ---------------------------------------------------------------------------
// Host call trampoline invoked by addons
// ---------------------------------------------------------------------------

int32_t c_host_call_trampoline(
    void *host_ctx,
    uint32_t op,
    const uint8_t *req_ptr,
    size_t req_len,
    WriteBytesFn resp_cb,
    void *resp_ctx) {
    if (!host_ctx) {
        xb_set_error("null host context");
        return -1;
    }
    XbNatTlsState *tls = xb_tls_get(true);
    if (!tls) {
        xb_set_error("failed to initialize thread-local storage");
        return -1;
    }
    if (tls->host_depth >= XB_NAT_MAX_DEPTH) {
        xb_set_error("host call reentrancy depth exceeded");
        return -1;
    }
    uint32_t idx = tls->host_depth;
    XbNatRespBuf *frame = &tls->host_frames[idx];
    xb_resp_reset_for_reuse(frame);
    tls->host_depth = idx + 1u;

    const uint8_t *req = req_ptr;
    size_t rlen = req_len;
    if (!req || rlen == 0u) {
        req = g_empty_byte;
        rlen = 0u;
    }

#if defined(_WIN32)
    int32_t rc = xb_nat_host_trampoline_c((uint64_t)(uintptr_t)host_ctx, op, req, rlen);
#else
    int32_t rc = xb_nat_host_trampoline_c
        ? xb_nat_host_trampoline_c((uint64_t)(uintptr_t)host_ctx, op, req, rlen)
        : -1;
#endif

    bool resp_failed = frame->failed;
    if (resp_cb && !resp_failed && frame->len > 0u && frame->buf) {
        resp_cb(resp_ctx, frame->buf, frame->len);
    }
    if (resp_failed && rc == 0) {
        rc = -1;
    }
    xb_resp_reset_for_reuse(frame);
    tls->host_depth = idx;
    return rc;
}

int32_t xb_nat_set_trampoline_resp(const uint8_t *data, size_t len) {
    if (len == 0u) {
        XbNatTlsState *tls = xb_tls_get(false);
        if (tls) {
            XbNatRespBuf *frame = (tls->host_depth > 0u)
                ? &tls->host_frames[tls->host_depth - 1u]
                : &tls->orphan_trampoline_resp;
            frame->len = 0u;
            frame->failed = false;
        }
        return 0;
    }
    XbNatTlsState *tls = xb_tls_get(true);
    if (!tls) {
        xb_set_error("failed to initialize thread-local storage");
        return -1;
    }
    XbNatRespBuf *frame = (tls->host_depth > 0u)
        ? &tls->host_frames[tls->host_depth - 1u]
        : &tls->orphan_trampoline_resp;
    const char *err = NULL;
    if (!xb_resp_assign(frame, data, len, &err)) {
        xb_set_error(err ? err : "failed storing host trampoline response");
        return -1;
    }
    return 0;
}

// ---------------------------------------------------------------------------
// Library open/close/error
// ---------------------------------------------------------------------------

uint64_t xb_nat_open(const char *path) {
    xb_clear_error();
    if (!path || path[0] == '\0') {
        xb_set_error("empty addon path");
        return 0u;
    }
    void *raw = xb_nat_os_open(path);
    if (!raw) {
        return 0u;
    }
    uint64_t handle = xb_nat_lib_insert(raw);
    if (handle == 0u) {
        (void)xb_nat_os_close(raw);
        xb_set_error("native library table full");
        return 0u;
    }
    return handle;
}

int32_t xb_nat_close(uint64_t lib) {
    if (lib == 0u) {
        xb_clear_error();
        return 0;
    }
    uint32_t idx = 0u;
    uint32_t gen = 0u;
    if (!xb_nat_parse_handle(lib, XB_NAT_KIND_LIB, XB_NAT_MAX_LIBS, &idx, &gen)) {
        xb_set_error("invalid library handle");
        return -1;
    }
    void *raw_to_close = NULL;
    xb_lock();
    XbNatLibEntry *e = &g_libs[idx];
    if (e->generation != gen || e->state == XB_NAT_ENTRY_FREE) {
        xb_unlock();
        xb_set_error("invalid or stale library handle");
        return -1;
    }
    if (e->state == XB_NAT_ENTRY_TEARING_DOWN) {
        xb_unlock();
        return 0;
    }
    e->closing = true;
    if (e->refs == 0u) {
        e->state = XB_NAT_ENTRY_TEARING_DOWN;
        raw_to_close = e->raw_handle;
        e->raw_handle = NULL;
    }
    xb_unlock();
    if (raw_to_close) {
        xb_clear_error();
        int32_t rc = xb_nat_os_close(raw_to_close);
        xb_lock();
        g_libs[idx].closing = false;
        g_libs[idx].refs = 0u;
        g_libs[idx].state = XB_NAT_ENTRY_FREE;
        g_libs[idx].generation = xb_nat_next_gen(g_libs[idx].generation);
        xb_unlock();
        return rc;
    }
    return 0;
}

uint64_t xb_nat_last_error(uint8_t *out, size_t len) {
    if (!out || len == 0u) {
        return 0u;
    }
    size_t n = strlen(g_last_error);
    if (n > len) {
        n = len;
    }
    if (n > 0u) {
        memcpy(out, g_last_error, n);
    }
    return (uint64_t)n;
}

// ---------------------------------------------------------------------------
// Addon init / slot management
// ---------------------------------------------------------------------------

uint64_t xb_nat_init_addon(
    uint64_t lib_handle,
    uint64_t host_ctx,
    const uint8_t *cfg_ptr,
    size_t cfg_len) {
    xb_clear_error();
    if (!lib_handle) {
        xb_set_error("null library handle");
        return 0u;
    }
    uint32_t lib_idx = 0u;
    uint32_t lib_gen = 0u;
    void *raw_lib = NULL;
    if (!xb_nat_lib_acquire(lib_handle, &lib_idx, &lib_gen, &raw_lib)) {
        xb_set_error("invalid, stale, or closing library handle");
        return 0u;
    }
#if defined(_WIN32)
    FARPROC sym = GetProcAddress((HMODULE)raw_lib, "beichen_native_addon_init");
    if (!sym) {
        DWORD sym_err = GetLastError();
        xb_nat_lib_release(lib_idx, lib_gen, false, NULL);
        xb_set_win32_error("missing symbol beichen_native_addon_init", sym_err);
        return 0u;
    }
    AddonInitFn init_fn = (AddonInitFn)(uintptr_t)sym;
#else
    dlerror();
    void *sym = dlsym(raw_lib, "beichen_native_addon_init");
    const char *derr = dlerror();
    if (!sym || derr != NULL) {
        char msg[320];
        snprintf(msg, sizeof(msg), "%s",
                 derr ? derr : "missing symbol beichen_native_addon_init");
        xb_nat_lib_release(lib_idx, lib_gen, false, NULL);
        xb_set_error(msg);
        return 0u;
    }
    AddonInitFn init_fn = (AddonInitFn)(uintptr_t)sym;
#endif

    AddonVtable vt;
    memset(&vt, 0, sizeof(vt));
    HostHandle host = xb_make_host(host_ctx);

    const uint8_t *cfg = cfg_ptr;
    size_t clen = cfg_len;
    if (!cfg || clen == 0u) {
        cfg = g_empty_byte;
        clen = 0u;
    }

    int32_t rc = init_fn(host, cfg, clen, &vt);
    if (rc != 0) {
        char msg[160];
        snprintf(msg, sizeof(msg),
                 "beichen_native_addon_init returned error status %d", (int)rc);
        xb_nat_lib_release(lib_idx, lib_gen, false, NULL);
        xb_set_error(msg);
        return 0u;
    }
    char vmsg[160];
    if (!xb_nat_validate_vtable(&vt, sizeof(vt), vmsg, sizeof(vmsg))) {
        /* Never invoke callbacks (including destroy) on an ABI-incompatible vtable. */
        xb_nat_lib_release(lib_idx, lib_gen, false, NULL);
        xb_set_error(vmsg);
        return 0u;
    }

    XbNatSlotObj *obj = (XbNatSlotObj *)calloc(1u, sizeof(XbNatSlotObj));
    if (!obj) {
        if (vt.destroy) {
            vt.destroy(vt.addon_ctx);
        }
        xb_nat_lib_release(lib_idx, lib_gen, false, NULL);
        xb_set_error("out of memory allocating addon slot");
        return 0u;
    }
    obj->lib_handle = lib_handle;
    obj->lib_idx = lib_idx;
    obj->lib_gen = lib_gen;
    obj->vt_size = sizeof(vt);
    obj->vt = vt;
    if (vt.name_ptr && vt.name_len > 0u) {
        size_t n = vt.name_len;
        if (n > XB_NAT_NAME_MAX - 1u) {
            n = XB_NAT_NAME_MAX - 1u;
        }
        memcpy(obj->name, vt.name_ptr, n);
        obj->name[n] = '\0';
    } else {
        memcpy(obj->name, "native-addon", 13u);
    }

    uint64_t slot_handle = 0u;
    bool lib_closed = false;
    xb_lock();
    if (g_libs[lib_idx].state != XB_NAT_ENTRY_ACTIVE ||
        g_libs[lib_idx].generation != lib_gen ||
        g_libs[lib_idx].closing) {
        lib_closed = true;
    } else {
        for (uint32_t i = 0u; i < XB_NAT_MAX_SLOTS; i++) {
            if (g_slots[i].state == XB_NAT_ENTRY_FREE) {
                uint32_t gen = xb_nat_next_gen(g_slots[i].generation);
                g_slots[i].generation = gen;
                g_slots[i].state = XB_NAT_ENTRY_ACTIVE;
                g_slots[i].closing = false;
                g_slots[i].refs = 0u;
                g_slots[i].obj = obj;
                slot_handle = xb_nat_make_handle(XB_NAT_KIND_SLOT, gen, i);
                break;
            }
        }
    }
    xb_unlock();

    if (slot_handle == 0u) {
        if (xb_nat_slot_vt_valid(obj) && obj->vt.destroy) {
            obj->vt.destroy(obj->vt.addon_ctx);
        }
        free(obj);
        xb_nat_lib_release(lib_idx, lib_gen, false, NULL);
        xb_set_error(lib_closed
                         ? "library closed during addon initialization"
                         : "native addon slot table full");
        return 0u;
    }
    /* Ownership of lib's ref transfers to the published addon slot. */
    return slot_handle;
}

uint64_t xb_nat_addon_name(uint64_t slot_raw, uint8_t *out, size_t out_len) {
    if (!slot_raw || !out || out_len == 0u) {
        return 0u;
    }
    uint32_t s_idx = 0u;
    uint32_t s_gen = 0u;
    XbNatSlotObj *obj = NULL;
    if (!xb_nat_slot_acquire(slot_raw, &s_idx, &s_gen, &obj)) {
        return 0u;
    }
    size_t n = strlen(obj->name);
    if (n > out_len - 1u) {
        n = out_len - 1u;
    }
    if (n > 0u) {
        memcpy(out, obj->name, n);
    }
    out[n] = '\0';
    xb_nat_slot_release(s_idx, s_gen);
    return (uint64_t)n;
}

// ---------------------------------------------------------------------------
// Vtable wrappers
// ---------------------------------------------------------------------------

int32_t xb_nat_on_enable(uint64_t slot_raw, uint64_t host_ctx) {
    if (!slot_raw) {
        return -1;
    }
    uint32_t s_idx = 0u;
    uint32_t s_gen = 0u;
    XbNatSlotObj *obj = NULL;
    if (!xb_nat_slot_acquire(slot_raw, &s_idx, &s_gen, &obj)) {
        xb_set_error("invalid, stale, or closing addon slot handle");
        return -1;
    }
    int32_t rc = -1;
    if (xb_nat_slot_vt_valid(obj)) {
        rc = obj->vt.on_enable
            ? obj->vt.on_enable(obj->vt.addon_ctx, xb_make_host(host_ctx))
            : 0;
    }
    xb_nat_slot_release(s_idx, s_gen);
    return rc;
}

int32_t xb_nat_on_disable(uint64_t slot_raw, uint64_t host_ctx) {
    if (!slot_raw) {
        return 0;
    }
    uint32_t s_idx = 0u;
    uint32_t s_gen = 0u;
    XbNatSlotObj *obj = NULL;
    if (!xb_nat_slot_acquire(slot_raw, &s_idx, &s_gen, &obj)) {
        xb_set_error("invalid, stale, or closing addon slot handle");
        return -1;
    }
    if (xb_nat_slot_vt_valid(obj) && obj->vt.on_disable) {
        obj->vt.on_disable(obj->vt.addon_ctx, xb_make_host(host_ctx));
    }
    xb_nat_slot_release(s_idx, s_gen);
    return 0;
}

int32_t xb_nat_on_tick(uint64_t slot_raw, uint64_t host_ctx, uint64_t tick) {
    if (!slot_raw) {
        return 0;
    }
    uint32_t s_idx = 0u;
    uint32_t s_gen = 0u;
    XbNatSlotObj *obj = NULL;
    if (!xb_nat_slot_acquire(slot_raw, &s_idx, &s_gen, &obj)) {
        xb_set_error("invalid, stale, or closing addon slot handle");
        return -1;
    }
    if (xb_nat_slot_vt_valid(obj) && obj->vt.on_tick) {
        obj->vt.on_tick(obj->vt.addon_ctx, xb_make_host(host_ctx), tick);
    }
    xb_nat_slot_release(s_idx, s_gen);
    return 0;
}

int32_t xb_nat_on_event(
    uint64_t slot_raw,
    uint64_t host_ctx,
    uint32_t kind,
    const uint8_t *payload,
    size_t len) {
    if (!slot_raw) {
        xb_clear_last_direct();
        return -1;
    }
    uint32_t s_idx = 0u;
    uint32_t s_gen = 0u;
    XbNatSlotObj *obj = NULL;
    if (!xb_nat_slot_acquire(slot_raw, &s_idx, &s_gen, &obj)) {
        xb_clear_last_direct();
        xb_set_error("invalid, stale, or closing addon slot handle");
        return -1;
    }
    if (!xb_nat_slot_vt_valid(obj) || !obj->vt.on_event) {
        xb_nat_slot_release(s_idx, s_gen);
        xb_clear_last_direct();
        return -1;
    }
    XbNatTlsState *tls = xb_tls_get(true);
    if (!tls) {
        xb_nat_slot_release(s_idx, s_gen);
        xb_set_error("failed to initialize thread-local storage");
        return -1;
    }
    uint32_t frame_idx = 0u;
    XbNatRespBuf *frame = xb_push_direct_frame(tls, &frame_idx);
    if (!frame) {
        xb_nat_slot_release(s_idx, s_gen);
        return -1;
    }
    const uint8_t *data = payload;
    size_t dlen = len;
    if (!data || dlen == 0u) {
        data = g_empty_byte;
        dlen = 0u;
    }
    int32_t rc = obj->vt.on_event(
        obj->vt.addon_ctx, xb_make_host(host_ctx), kind, data, dlen,
        xb_capture_write, frame);
    if (frame->failed && rc == 0) {
        rc = -1;
    }
    xb_nat_slot_release(s_idx, s_gen);
    xb_pop_direct_frame(tls, frame_idx);
    return rc;
}

int32_t xb_nat_on_command(
    uint64_t slot_raw,
    uint64_t host_ctx,
    const uint8_t *req,
    size_t len) {
    if (!slot_raw) {
        xb_clear_last_direct();
        return -1;
    }
    uint32_t s_idx = 0u;
    uint32_t s_gen = 0u;
    XbNatSlotObj *obj = NULL;
    if (!xb_nat_slot_acquire(slot_raw, &s_idx, &s_gen, &obj)) {
        xb_clear_last_direct();
        xb_set_error("invalid, stale, or closing addon slot handle");
        return -1;
    }
    if (!xb_nat_slot_vt_valid(obj) || !obj->vt.on_command) {
        xb_nat_slot_release(s_idx, s_gen);
        xb_clear_last_direct();
        return -1;
    }
    XbNatTlsState *tls = xb_tls_get(true);
    if (!tls) {
        xb_nat_slot_release(s_idx, s_gen);
        xb_set_error("failed to initialize thread-local storage");
        return -1;
    }
    uint32_t frame_idx = 0u;
    XbNatRespBuf *frame = xb_push_direct_frame(tls, &frame_idx);
    if (!frame) {
        xb_nat_slot_release(s_idx, s_gen);
        return -1;
    }
    const uint8_t *data = req;
    size_t dlen = len;
    if (!data || dlen == 0u) {
        data = g_empty_byte;
        dlen = 0u;
    }
    int32_t rc = obj->vt.on_command(
        obj->vt.addon_ctx, xb_make_host(host_ctx), data, dlen,
        xb_capture_write, frame);
    if (frame->failed && rc == 0) {
        rc = -1;
    }
    xb_nat_slot_release(s_idx, s_gen);
    xb_pop_direct_frame(tls, frame_idx);
    return rc;
}

int32_t xb_nat_on_tab_complete(
    uint64_t slot_raw,
    uint64_t host_ctx,
    const uint8_t *req,
    size_t len) {
    if (!slot_raw) {
        xb_clear_last_direct();
        return -1;
    }
    uint32_t s_idx = 0u;
    uint32_t s_gen = 0u;
    XbNatSlotObj *obj = NULL;
    if (!xb_nat_slot_acquire(slot_raw, &s_idx, &s_gen, &obj)) {
        xb_clear_last_direct();
        xb_set_error("invalid, stale, or closing addon slot handle");
        return -1;
    }
    if (!xb_nat_slot_vt_valid(obj) || !obj->vt.on_tab_complete) {
        xb_nat_slot_release(s_idx, s_gen);
        xb_clear_last_direct();
        return -1;
    }
    XbNatTlsState *tls = xb_tls_get(true);
    if (!tls) {
        xb_nat_slot_release(s_idx, s_gen);
        xb_set_error("failed to initialize thread-local storage");
        return -1;
    }
    uint32_t frame_idx = 0u;
    XbNatRespBuf *frame = xb_push_direct_frame(tls, &frame_idx);
    if (!frame) {
        xb_nat_slot_release(s_idx, s_gen);
        return -1;
    }
    const uint8_t *data = req;
    size_t dlen = len;
    if (!data || dlen == 0u) {
        data = g_empty_byte;
        dlen = 0u;
    }
    int32_t rc = obj->vt.on_tab_complete(
        obj->vt.addon_ctx, xb_make_host(host_ctx), data, dlen,
        xb_capture_write, frame);
    if (frame->failed && rc == 0) {
        rc = -1;
    }
    xb_nat_slot_release(s_idx, s_gen);
    xb_pop_direct_frame(tls, frame_idx);
    return rc;
}

uint64_t xb_nat_listened_events(uint64_t slot_raw) {
    if (!slot_raw) {
        return 0u;
    }
    uint32_t s_idx = 0u;
    uint32_t s_gen = 0u;
    XbNatSlotObj *obj = NULL;
    if (!xb_nat_slot_acquire(slot_raw, &s_idx, &s_gen, &obj)) {
        return 0u;
    }
    uint64_t mask = 0u;
    if (xb_nat_slot_vt_valid(obj) && obj->vt.listened_events) {
        mask = obj->vt.listened_events(obj->vt.addon_ctx);
    }
    xb_nat_slot_release(s_idx, s_gen);
    return mask;
}

uint8_t xb_nat_owns_command(uint64_t slot_raw, const uint8_t *label, size_t len) {
    if (!slot_raw || !label || len == 0u) {
        return 0u;
    }
    uint32_t s_idx = 0u;
    uint32_t s_gen = 0u;
    XbNatSlotObj *obj = NULL;
    if (!xb_nat_slot_acquire(slot_raw, &s_idx, &s_gen, &obj)) {
        return 0u;
    }
    uint8_t owned = 0u;
    if (xb_nat_slot_vt_valid(obj) && obj->vt.owns_command) {
        uint8_t lower[256];
        const uint8_t *probe = label;
        size_t plen = len;
        if (len <= sizeof(lower)) {
            for (size_t i = 0u; i < len; i++) {
                uint8_t c = label[i];
                if (c >= (uint8_t)'A' && c <= (uint8_t)'Z') {
                    c = (uint8_t)(c + 32u);
                }
                lower[i] = c;
            }
            probe = lower;
            plen = len;
        }
        owned = obj->vt.owns_command(obj->vt.addon_ctx, probe, plen) ? 1u : 0u;
    }
    xb_nat_slot_release(s_idx, s_gen);
    return owned;
}

int32_t xb_nat_destroy(uint64_t slot_raw) {
    if (slot_raw == 0u) {
        xb_clear_error();
        return 0;
    }
    uint32_t idx = 0u;
    uint32_t gen = 0u;
    if (!xb_nat_parse_handle(slot_raw, XB_NAT_KIND_SLOT, XB_NAT_MAX_SLOTS, &idx, &gen)) {
        xb_set_error("invalid addon slot handle");
        return -1;
    }
    XbNatSlotObj *to_destroy = NULL;
    xb_lock();
    XbNatSlotEntry *e = &g_slots[idx];
    if (e->generation != gen || e->state == XB_NAT_ENTRY_FREE) {
        xb_unlock();
        xb_set_error("invalid or stale addon slot handle");
        return -1;
    }
    if (e->state == XB_NAT_ENTRY_TEARING_DOWN) {
        xb_unlock();
        return 0;
    }
    e->closing = true;
    if (e->refs == 0u) {
        e->state = XB_NAT_ENTRY_TEARING_DOWN;
        to_destroy = e->obj;
        e->obj = NULL;
    }
    xb_unlock();
    if (to_destroy) {
        xb_clear_error();
        return xb_nat_slot_teardown(idx, gen, to_destroy);
    }
    return 0;
}

// ---------------------------------------------------------------------------
// Response retrieval for direct vtable calls
// ---------------------------------------------------------------------------

uint64_t xb_nat_resp_len(void) {
    XbNatTlsState *tls = xb_tls_get(false);
    if (!tls || !tls->has_last_direct || tls->last_direct_idx >= XB_NAT_MAX_DEPTH) {
        return 0u;
    }
    const XbNatRespBuf *b = &tls->direct_frames[tls->last_direct_idx];
    if (b->failed || !b->buf) {
        return 0u;
    }
    return (uint64_t)b->len;
}

uint64_t xb_nat_copy_resp(uint8_t *out, size_t len) {
    if (!out || len == 0u) {
        return 0u;
    }
    XbNatTlsState *tls = xb_tls_get(false);
    if (!tls || !tls->has_last_direct || tls->last_direct_idx >= XB_NAT_MAX_DEPTH) {
        return 0u;
    }
    const XbNatRespBuf *b = &tls->direct_frames[tls->last_direct_idx];
    if (b->failed || b->len == 0u || !b->buf) {
        return 0u;
    }
    size_t n = b->len;
    if (n > len) {
        n = len;
    }
    memcpy(out, b->buf, n);
    return (uint64_t)n;
}

// ---------------------------------------------------------------------------
// Server hook addresses for xb_native_abi.hook_register
// ---------------------------------------------------------------------------

uint64_t xb_nat_get_hook_addr(uint32_t idx) {
    if (idx == 0u) {
        return (uint64_t)(uintptr_t)&xb_nat_dispatch_envelope_c;
    }
    return 0u;
}
