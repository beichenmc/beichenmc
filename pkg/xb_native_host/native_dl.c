/* SPDX-License-Identifier: MIT
 * MIT-licensed C11 dynamic addon loader and C-ABI vtable invoker for
 * xb_native_host. Matches the `HostHandle` / `AddonVtable` layout from
 * `beichen-native-abi` (ABI version 1).
 */
// Reentrancy: host calls invoked from inside addon callbacks can themselves
// trigger nested addon callbacks, so both the trampoline response buffers and
// the direct-invocation response buffers live in small thread-local depth
// stacks. Outer response bytes are never clobbered by inner calls.

#include <dlfcn.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define XB_NAT_ABI_VERSION 1u
#define XB_NAT_MAX_DEPTH 8u
#define XB_NAT_NAME_MAX 128u

// ---------------------------------------------------------------------------
// Blood @c_fn entrypoints defined by dispatch.blood / events.blood
// ---------------------------------------------------------------------------

__attribute__((weak))
extern int32_t xb_nat_host_trampoline_c(
    uint64_t host_ctx,
    uint32_t op,
    const uint8_t *req_ptr,
    size_t req_len);

__attribute__((weak))
extern int32_t xb_nat_dispatch_envelope_c(uint64_t env_box);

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

typedef struct NativeAddonSlot {
    uint64_t lib_handle;
    AddonVtable vt;
    char name[XB_NAT_NAME_MAX];
} NativeAddonSlot;

// ---------------------------------------------------------------------------
// Thread-local state
// ---------------------------------------------------------------------------

typedef struct XbNatRespBuf {
    uint8_t *buf;
    size_t len;
    size_t cap;
} XbNatRespBuf;

static _Thread_local XbNatRespBuf g_host_frames[XB_NAT_MAX_DEPTH];
static _Thread_local uint32_t g_host_depth = 0u;
static _Thread_local XbNatRespBuf g_direct_frames[XB_NAT_MAX_DEPTH];
static _Thread_local uint32_t g_direct_depth = 0u;
static _Thread_local XbNatRespBuf *g_last_direct = NULL;
static _Thread_local XbNatRespBuf g_fallback_frame = { NULL, 0u, 0u };
static _Thread_local char g_last_error[512] = { 0 };

static const uint8_t g_empty_byte[1] = { 0u };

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

static int xb_resp_assign(XbNatRespBuf *b, const uint8_t *data, size_t len) {
    if (!b) {
        return 0;
    }
    if (!data || len == 0u) {
        b->len = 0u;
        return 1;
    }
    if (len > b->cap) {
        size_t ncap = len < 64u ? 64u : len;
        uint8_t *nb = (uint8_t *)realloc(b->buf, ncap);
        if (!nb) {
            return 0;
        }
        b->buf = nb;
        b->cap = ncap;
    }
    memcpy(b->buf, data, len);
    b->len = len;
    return 1;
}

static void xb_capture_write(void *ctx, const uint8_t *data, size_t len) {
    XbNatRespBuf *b = (XbNatRespBuf *)ctx;
    if (!b) {
        return;
    }
    if (!xb_resp_assign(b, data, len)) {
        b->len = 0u;
    }
}

static XbNatRespBuf *xb_push_direct_frame(void) {
    if (g_direct_depth >= XB_NAT_MAX_DEPTH) {
        g_fallback_frame.len = 0u;
        return &g_fallback_frame;
    }
    XbNatRespBuf *frame = &g_direct_frames[g_direct_depth];
    frame->len = 0u;
    g_direct_depth += 1u;
    return frame;
}

static void xb_pop_direct_frame(XbNatRespBuf *frame) {
    if (frame >= &g_direct_frames[0] && frame < &g_direct_frames[XB_NAT_MAX_DEPTH]) {
        if (g_direct_depth > 0u) {
            g_direct_depth -= 1u;
        }
    }
    g_last_direct = frame;
}

static HostHandle xb_make_host(uint64_t host_ctx) {
    HostHandle host;
    host.ctx = (void *)(uintptr_t)host_ctx;
    host.call = c_host_call_trampoline;
    return host;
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
    if (g_host_depth >= XB_NAT_MAX_DEPTH) {
        xb_set_error("host call reentrancy depth exceeded");
        return -1;
    }
    uint32_t idx = g_host_depth;
    XbNatRespBuf *frame = &g_host_frames[idx];
    frame->len = 0u;
    g_host_depth = idx + 1u;

    const uint8_t *req = req_ptr;
    size_t rlen = req_len;
    if (!req || rlen == 0u) {
        req = g_empty_byte;
        rlen = 0u;
    }

    int32_t rc = xb_nat_host_trampoline_c
        ? xb_nat_host_trampoline_c((uint64_t)(uintptr_t)host_ctx, op, req, rlen)
        : -1;

    g_host_depth = idx;

    if (resp_cb && frame->len > 0u && frame->buf) {
        resp_cb(resp_ctx, frame->buf, frame->len);
    }
    return rc;
}

int32_t xb_nat_set_trampoline_resp(const uint8_t *data, size_t len) {
    XbNatRespBuf *frame =
        (g_host_depth > 0u) ? &g_host_frames[g_host_depth - 1u] : &g_fallback_frame;
    if (!xb_resp_assign(frame, data, len)) {
        xb_set_error("out of memory storing host trampoline response");
        frame->len = 0u;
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
    dlerror();
    void *h = dlopen(path, RTLD_NOW | RTLD_LOCAL);
    if (!h) {
        const char *err = dlerror();
        xb_set_error(err ? err : "dlopen failed");
        return 0u;
    }
    return (uint64_t)(uintptr_t)h;
}

int32_t xb_nat_close(uint64_t lib) {
    xb_clear_error();
    if (!lib) {
        return 0;
    }
    dlerror();
    int rc = dlclose((void *)(uintptr_t)lib);
    if (rc != 0) {
        const char *err = dlerror();
        xb_set_error(err ? err : "dlclose failed");
    }
    return (int32_t)rc;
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
    dlerror();
    void *sym = dlsym((void *)(uintptr_t)lib_handle, "beichen_native_addon_init");
    const char *derr = dlerror();
    if (!sym || derr != NULL) {
        xb_set_error(derr ? derr : "missing symbol beichen_native_addon_init");
        return 0u;
    }
    AddonInitFn init_fn = (AddonInitFn)(uintptr_t)sym;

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
        xb_set_error(msg);
        return 0u;
    }
    if (vt.abi_version != XB_NAT_ABI_VERSION) {
        if (vt.destroy) {
            vt.destroy(vt.addon_ctx);
        }
        char msg[160];
        snprintf(msg, sizeof(msg),
                 "ABI version mismatch: addon=%u, host=%u",
                 (unsigned)vt.abi_version, (unsigned)XB_NAT_ABI_VERSION);
        xb_set_error(msg);
        return 0u;
    }

    NativeAddonSlot *slot = (NativeAddonSlot *)calloc(1u, sizeof(NativeAddonSlot));
    if (!slot) {
        if (vt.destroy) {
            vt.destroy(vt.addon_ctx);
        }
        xb_set_error("out of memory allocating addon slot");
        return 0u;
    }
    slot->lib_handle = lib_handle;
    slot->vt = vt;
    if (vt.name_ptr && vt.name_len > 0u) {
        size_t n = vt.name_len;
        if (n > XB_NAT_NAME_MAX - 1u) {
            n = XB_NAT_NAME_MAX - 1u;
        }
        memcpy(slot->name, vt.name_ptr, n);
        slot->name[n] = '\0';
    } else {
        memcpy(slot->name, "native-addon", 13u);
    }
    return (uint64_t)(uintptr_t)slot;
}

uint64_t xb_nat_addon_name(uint64_t slot_raw, uint8_t *out, size_t out_len) {
    if (!slot_raw || !out || out_len == 0u) {
        return 0u;
    }
    NativeAddonSlot *slot = (NativeAddonSlot *)(uintptr_t)slot_raw;
    size_t n = strlen(slot->name);
    if (n > out_len - 1u) {
        n = out_len - 1u;
    }
    if (n > 0u) {
        memcpy(out, slot->name, n);
    }
    out[n] = '\0';
    return (uint64_t)n;
}

// ---------------------------------------------------------------------------
// Vtable wrappers
// ---------------------------------------------------------------------------

int32_t xb_nat_on_enable(uint64_t slot_raw, uint64_t host_ctx) {
    if (!slot_raw) {
        return -1;
    }
    NativeAddonSlot *slot = (NativeAddonSlot *)(uintptr_t)slot_raw;
    if (!slot->vt.on_enable) {
        return -1;
    }
    return slot->vt.on_enable(slot->vt.addon_ctx, xb_make_host(host_ctx));
}

int32_t xb_nat_on_disable(uint64_t slot_raw, uint64_t host_ctx) {
    if (!slot_raw) {
        return 0;
    }
    NativeAddonSlot *slot = (NativeAddonSlot *)(uintptr_t)slot_raw;
    if (!slot->vt.on_disable) {
        return 0;
    }
    slot->vt.on_disable(slot->vt.addon_ctx, xb_make_host(host_ctx));
    return 0;
}

int32_t xb_nat_on_tick(uint64_t slot_raw, uint64_t host_ctx, uint64_t tick) {
    if (!slot_raw) {
        return 0;
    }
    NativeAddonSlot *slot = (NativeAddonSlot *)(uintptr_t)slot_raw;
    if (!slot->vt.on_tick) {
        return 0;
    }
    slot->vt.on_tick(slot->vt.addon_ctx, xb_make_host(host_ctx), tick);
    return 0;
}

int32_t xb_nat_on_event(
    uint64_t slot_raw,
    uint64_t host_ctx,
    uint32_t kind,
    const uint8_t *payload,
    size_t len) {
    if (!slot_raw) {
        return -1;
    }
    NativeAddonSlot *slot = (NativeAddonSlot *)(uintptr_t)slot_raw;
    if (!slot->vt.on_event) {
        return -1;
    }
    const uint8_t *data = payload;
    size_t dlen = len;
    if (!data || dlen == 0u) {
        data = g_empty_byte;
        dlen = 0u;
    }
    XbNatRespBuf *frame = xb_push_direct_frame();
    int32_t rc = slot->vt.on_event(
        slot->vt.addon_ctx, xb_make_host(host_ctx), kind, data, dlen,
        xb_capture_write, frame);
    xb_pop_direct_frame(frame);
    return rc;
}

int32_t xb_nat_on_command(
    uint64_t slot_raw,
    uint64_t host_ctx,
    const uint8_t *req,
    size_t len) {
    if (!slot_raw) {
        return -1;
    }
    NativeAddonSlot *slot = (NativeAddonSlot *)(uintptr_t)slot_raw;
    if (!slot->vt.on_command) {
        return -1;
    }
    const uint8_t *data = req;
    size_t dlen = len;
    if (!data || dlen == 0u) {
        data = g_empty_byte;
        dlen = 0u;
    }
    XbNatRespBuf *frame = xb_push_direct_frame();
    int32_t rc = slot->vt.on_command(
        slot->vt.addon_ctx, xb_make_host(host_ctx), data, dlen,
        xb_capture_write, frame);
    xb_pop_direct_frame(frame);
    return rc;
}

int32_t xb_nat_on_tab_complete(
    uint64_t slot_raw,
    uint64_t host_ctx,
    const uint8_t *req,
    size_t len) {
    if (!slot_raw) {
        return -1;
    }
    NativeAddonSlot *slot = (NativeAddonSlot *)(uintptr_t)slot_raw;
    if (!slot->vt.on_tab_complete) {
        return -1;
    }
    const uint8_t *data = req;
    size_t dlen = len;
    if (!data || dlen == 0u) {
        data = g_empty_byte;
        dlen = 0u;
    }
    XbNatRespBuf *frame = xb_push_direct_frame();
    int32_t rc = slot->vt.on_tab_complete(
        slot->vt.addon_ctx, xb_make_host(host_ctx), data, dlen,
        xb_capture_write, frame);
    xb_pop_direct_frame(frame);
    return rc;
}

uint64_t xb_nat_listened_events(uint64_t slot_raw) {
    if (!slot_raw) {
        return 0u;
    }
    NativeAddonSlot *slot = (NativeAddonSlot *)(uintptr_t)slot_raw;
    if (!slot->vt.listened_events) {
        return 0u;
    }
    return slot->vt.listened_events(slot->vt.addon_ctx);
}

uint8_t xb_nat_owns_command(uint64_t slot_raw, const uint8_t *label, size_t len) {
    if (!slot_raw || !label || len == 0u) {
        return 0u;
    }
    NativeAddonSlot *slot = (NativeAddonSlot *)(uintptr_t)slot_raw;
    if (!slot->vt.owns_command) {
        return 0u;
    }
    uint8_t lower[256];
    const uint8_t *probe = label;
    size_t plen = len;
    if (len <= sizeof(lower)) {
        for (size_t i = 0; i < len; i++) {
            uint8_t c = label[i];
            if (c >= (uint8_t)'A' && c <= (uint8_t)'Z') {
                c = (uint8_t)(c + 32u);
            }
            lower[i] = c;
        }
        probe = lower;
        plen = len;
    }
    return slot->vt.owns_command(slot->vt.addon_ctx, probe, plen) ? 1u : 0u;
}

int32_t xb_nat_destroy(uint64_t slot_raw) {
    if (!slot_raw) {
        return 0;
    }
    NativeAddonSlot *slot = (NativeAddonSlot *)(uintptr_t)slot_raw;
    if (slot->vt.destroy) {
        slot->vt.destroy(slot->vt.addon_ctx);
    }
    if (slot->lib_handle) {
        dlclose((void *)(uintptr_t)slot->lib_handle);
    }
    free(slot);
    return 0;
}

// ---------------------------------------------------------------------------
// Response retrieval for direct vtable calls
// ---------------------------------------------------------------------------

uint64_t xb_nat_resp_len(void) {
    if (!g_last_direct) {
        return 0u;
    }
    return (uint64_t)g_last_direct->len;
}

uint64_t xb_nat_copy_resp(uint8_t *out, size_t len) {
    if (!out || len == 0u || !g_last_direct || g_last_direct->len == 0u) {
        return 0u;
    }
    size_t n = g_last_direct->len;
    if (n > len) {
        n = len;
    }
    if (n > 0u && g_last_direct->buf) {
        memcpy(out, g_last_direct->buf, n);
    }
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
