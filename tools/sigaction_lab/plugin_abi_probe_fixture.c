/* SPDX-License-Identifier: MIT */
#define _GNU_SOURCE

#include "lab_proto.h"

#include <stdint.h>

/* Intentionally exports ONLY xb_plugin_on_event (no xb_plugin_abi_version)
 * to exercise the ctx_handle == 0 ABI probe fallback path in dl_host.c. */
int32_t xb_plugin_on_event(uint64_t ctx_handle) {
    if (ctx_handle == 0u) {
        return (int32_t)LAB_ABI_VERSION;
    }
    lab_event_req_t *req = (lab_event_req_t *)(uintptr_t)ctx_handle;
    req->entered = 1;
    if (req->mode == LAB_MODE_RAISE) {
        int rc = raise(req->sig);
        req->observed_rc = rc;
        req->completed = 1;
        return req->arg_i32;
    }
    if (req->mode == LAB_MODE_RETURN) {
        req->completed = 1;
        return req->arg_i32;
    }
    return -2;
}
