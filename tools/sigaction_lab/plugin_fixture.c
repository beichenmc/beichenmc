/* SPDX-License-Identifier: MIT */
#define _GNU_SOURCE

#include "lab_proto.h"

#include <errno.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <string.h>

static int32_t lab_dispatch_simple(lab_event_req_t *req, int32_t mode) {
    switch (mode) {
        case LAB_MODE_RETURN:
            req->completed = 1;
            return req->arg_i32;

        case LAB_MODE_RAISE: {
            int rc = raise(req->sig);
            req->observed_rc = rc;
            req->observed_errno = errno;
            req->completed = 1;
            return req->arg_i32;
        }

        case LAB_MODE_PTHREAD_KILL: {
            int rc = pthread_kill(pthread_self(), req->sig);
            req->observed_rc = rc;
            req->observed_errno = rc;
            req->completed = 1;
            return req->arg_i32;
        }

        case LAB_MODE_INSTALL_SIGACTION: {
            errno = 0;
            int rc = sigaction(req->sig, &req->new_sa, &req->observed_sa);
            req->observed_rc = rc;
            req->observed_errno = errno;
            req->completed = 1;
            return (rc == 0) ? req->arg_i32 : -1;
        }

        case LAB_MODE_QUERY_SIGACTION: {
            errno = 0;
            memset(&req->observed_sa, 0, sizeof(req->observed_sa));
            int rc = sigaction(req->sig, NULL, &req->observed_sa);
            req->observed_rc = rc;
            req->observed_errno = errno;
            req->completed = 1;
            return (rc == 0) ? req->arg_i32 : -1;
        }

        default:
            return -2;
    }
}

uint32_t xb_plugin_abi_version(void) {
    return LAB_ABI_VERSION;
}

int32_t xb_plugin_on_event(uint64_t ctx_handle) {
    if (ctx_handle == 0u) {
        return (int32_t)LAB_ABI_VERSION;
    }
    lab_event_req_t *req = (lab_event_req_t *)(uintptr_t)ctx_handle;
    req->entered = 1;
    if (req->entered_count != NULL) {
        *req->entered_count = *req->entered_count + 1;
    }

    switch (req->mode) {
        case LAB_MODE_RETURN:
        case LAB_MODE_RAISE:
        case LAB_MODE_PTHREAD_KILL:
        case LAB_MODE_INSTALL_SIGACTION:
        case LAB_MODE_QUERY_SIGACTION:
            return lab_dispatch_simple(req, req->mode);

        case LAB_MODE_NESTED_INVOKE: {
            if (req->invoke_cb == NULL) {
                return -3;
            }
            int32_t rc = req->invoke_cb(req->target_fn_handle, req->nested_ctx_handle);
            req->nested_rc = rc;
            if (req->sub_mode == LAB_MODE_RAISE) {
                (void)raise(req->sig);
            } else if (req->sub_mode == LAB_MODE_PTHREAD_KILL) {
                (void)pthread_kill(pthread_self(), req->sig);
            }
            req->completed = 1;
            return req->arg_i32;
        }

        case LAB_MODE_NESTED_CHURN: {
            if (req->invoke_cb == NULL) {
                return -3;
            }
            if (req->snap_begin != NULL) {
                req->snap_begin(req->hook_user);
            }
            int32_t last_rc = 0;
            for (uint32_t i = 0; i < req->iterations; i++) {
                last_rc = req->invoke_cb(req->target_fn_handle, req->nested_ctx_handle);
                if (last_rc != req->arg_i32) {
                    if (req->snap_end != NULL) {
                        req->snap_end(req->hook_user);
                    }
                    req->nested_rc = last_rc;
                    return -4;
                }
            }
            if (req->snap_end != NULL) {
                req->snap_end(req->hook_user);
            }
            req->nested_rc = last_rc;
            req->completed = 1;
            return req->arg_i32;
        }

        case LAB_MODE_BARRIER_SYNC: {
            if (req->on_enter != NULL) {
                req->on_enter(req->hook_user);
            }
            if (req->wait_proceed != NULL) {
                req->wait_proceed(req->hook_user);
            }
            return lab_dispatch_simple(req, req->sub_mode);
        }

        case LAB_MODE_RECURSE_DEPTH: {
            if (req->remaining_depth <= 1) {
                return lab_dispatch_simple(req, req->sub_mode);
            }
            if (req->invoke_cb == NULL) {
                return -3;
            }
            lab_event_req_t child = *req;
            child.remaining_depth = req->remaining_depth - 1;
            child.entered = 0;
            child.completed = 0;
            child.nested_rc = 0;
            int32_t rc = req->invoke_cb(req->target_fn_handle, (uint64_t)(uintptr_t)&child);
            req->nested_rc = rc;
            req->completed = 1;
            return rc;
        }

        default:
            return -2;
    }
}
