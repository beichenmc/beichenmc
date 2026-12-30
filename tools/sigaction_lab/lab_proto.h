/* SPDX-License-Identifier: MIT */
#ifndef XB_SIGACTION_LAB_PROTO_H
#define XB_SIGACTION_LAB_PROTO_H

#include <signal.h>
#include <stdint.h>

#define LAB_ABI_VERSION 0x58420002u

enum lab_event_mode {
    LAB_MODE_RETURN = 0,
    LAB_MODE_RAISE = 1,
    LAB_MODE_PTHREAD_KILL = 2,
    LAB_MODE_NESTED_INVOKE = 3,
    LAB_MODE_NESTED_CHURN = 4,
    LAB_MODE_INSTALL_SIGACTION = 5,
    LAB_MODE_QUERY_SIGACTION = 6,
    LAB_MODE_BARRIER_SYNC = 7,
    LAB_MODE_RECURSE_DEPTH = 8
};

typedef int32_t (*lab_invoke_fn)(uint64_t fn_handle, uint64_t ctx_handle);
typedef void (*lab_hook_fn)(void *user);

typedef struct lab_event_req {
    int32_t mode;
    int32_t sub_mode;
    int32_t arg_i32;
    int32_t sig;
    uint32_t iterations;
    int32_t remaining_depth;
    lab_invoke_fn invoke_cb;
    uint64_t target_fn_handle;
    uint64_t nested_ctx_handle;
    struct sigaction new_sa;
    struct sigaction observed_sa;
    volatile sig_atomic_t entered;
    volatile sig_atomic_t completed;
    volatile sig_atomic_t observed_rc;
    volatile sig_atomic_t observed_errno;
    volatile sig_atomic_t nested_rc;
    volatile sig_atomic_t *entered_count;
    lab_hook_fn on_enter;
    lab_hook_fn wait_proceed;
    lab_hook_fn snap_begin;
    lab_hook_fn snap_end;
    void *hook_user;
} lab_event_req_t;

#endif /* XB_SIGACTION_LAB_PROTO_H */
