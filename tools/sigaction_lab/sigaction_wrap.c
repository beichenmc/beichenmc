/* SPDX-License-Identifier: MIT */
#define _GNU_SOURCE

#include "sigaction_wrap.h"

#include <errno.h>
#include <stdatomic.h>
#include <stddef.h>
#include <string.h>

extern int __real_sigaction(int signum, const struct sigaction *act, struct sigaction *oldact);
int __wrap_sigaction(int signum, const struct sigaction *act, struct sigaction *oldact);

#define LAB_MAX_EXT_HANDLERS 16u

static const int g_lab_trap_sigs[LAB_TRAP_SIG_COUNT] = {
    SIGSEGV,
    SIGBUS,
    SIGFPE,
    SIGILL,
    SIGTRAP,
};

static _Atomic uintptr_t g_ext_handlers[LAB_MAX_EXT_HANDLERS];
static _Atomic size_t g_ext_handler_count;

static _Atomic uint64_t g_cnt_total;
static _Atomic uint64_t g_cnt_query;
static _Atomic uint64_t g_cnt_mutate;
static _Atomic uint64_t g_cnt_mutate_trap;
static _Atomic uint64_t g_cnt_mutate_ext;
static _Atomic uint64_t g_cnt_mutate_dfl;
static _Atomic uint64_t g_cnt_mutate_ign;
static _Atomic uint64_t g_cnt_mutate_other;
static _Atomic uint64_t g_cnt_non_trap_total;
static _Atomic uint64_t g_cnt_per_sig_query[LAB_TRAP_SIG_COUNT];
static _Atomic uint64_t g_cnt_per_sig_mutate[LAB_TRAP_SIG_COUNT];
static _Atomic uint64_t g_cnt_restorer_on_act;
static _Atomic uint64_t g_cnt_restorer_on_oldact;
static _Atomic uint64_t g_cnt_restorer_only_on_oldact;
static _Atomic uint64_t g_cnt_restorer_ptr_nonzero_oldact;
static _Atomic uint64_t g_cnt_redundant_same_handler;
static _Atomic uint64_t g_cnt_redundant_flags_only_restorer;

_Static_assert(sizeof(void (*)(int)) <= sizeof(uintptr_t),
               "plain signal handler pointer must fit in uintptr_t");
_Static_assert(sizeof(void (*)(int, siginfo_t *, void *)) <= sizeof(uintptr_t),
               "siginfo signal handler pointer must fit in uintptr_t");

uintptr_t lab_fn_to_uptr_plain(void (*fn)(int)) {
    uintptr_t v = 0;
    memcpy(&v, &fn, sizeof(fn));
    return v;
}

uintptr_t lab_fn_to_uptr_siginfo(void (*fn)(int, siginfo_t *, void *)) {
    uintptr_t v = 0;
    memcpy(&v, &fn, sizeof(fn));
    return v;
}

int lab_raw_sigaction(int signum, const struct sigaction *act, struct sigaction *oldact) {
    return __real_sigaction(signum, act, oldact);
}

int lab_trap_sig_index(int signum) {
    for (unsigned int i = 0; i < LAB_TRAP_SIG_COUNT; i++) {
        if (g_lab_trap_sigs[i] == signum) {
            return (int)i;
        }
    }
    return -1;
}

int lab_trap_sig_at(unsigned int idx) {
    if (idx >= LAB_TRAP_SIG_COUNT) {
        return 0;
    }
    return g_lab_trap_sigs[idx];
}

void lab_wrap_reset_ext_handlers(void) {
    atomic_store_explicit(&g_ext_handler_count, 0u, memory_order_release);
    for (size_t i = 0; i < LAB_MAX_EXT_HANDLERS; i++) {
        atomic_store_explicit(&g_ext_handlers[i], 0u, memory_order_relaxed);
    }
}

int lab_wrap_register_ext_handler(uintptr_t fn_addr) {
    if (fn_addr == 0u) {
        return -1;
    }
    size_t n = atomic_load_explicit(&g_ext_handler_count, memory_order_acquire);
    for (size_t i = 0; i < n && i < LAB_MAX_EXT_HANDLERS; i++) {
        if (atomic_load_explicit(&g_ext_handlers[i], memory_order_relaxed) == fn_addr) {
            return 0;
        }
    }
    if (n >= LAB_MAX_EXT_HANDLERS) {
        return -1;
    }
    atomic_store_explicit(&g_ext_handlers[n], fn_addr, memory_order_relaxed);
    atomic_store_explicit(&g_ext_handler_count, n + 1u, memory_order_release);
    return 0;
}

static int lab_is_registered_ext(uintptr_t fn_addr) {
    if (fn_addr == 0u) {
        return 0;
    }
    size_t n = atomic_load_explicit(&g_ext_handler_count, memory_order_acquire);
    if (n > LAB_MAX_EXT_HANDLERS) {
        n = LAB_MAX_EXT_HANDLERS;
    }
    for (size_t i = 0; i < n; i++) {
        if (atomic_load_explicit(&g_ext_handlers[i], memory_order_relaxed) == fn_addr) {
            return 1;
        }
    }
    return 0;
}

static int lab_same_handler_slot(const struct sigaction *a, const struct sigaction *b) {
    int a_info = (a->sa_flags & SA_SIGINFO) != 0;
    int b_info = (b->sa_flags & SA_SIGINFO) != 0;
    if (a_info != b_info) {
        return 0;
    }
    if (a_info) {
        return a->sa_sigaction == b->sa_sigaction;
    }
    return a->sa_handler == b->sa_handler;
}

/* Async-signal-safe wrapper: uses only relaxed/acquire atomic counters and
 * preserves errno across statistics updates without altering semantics. */
int __wrap_sigaction(int signum, const struct sigaction *act, struct sigaction *oldact) {
    /* Snapshot act before __real_sigaction if caller aliases act == oldact. */
    struct sigaction act_snap;
    const struct sigaction *act_in = act;
    if (act != NULL && act == oldact) {
        act_snap = *act;
        act_in = &act_snap;
    }

    int rc = __real_sigaction(signum, act, oldact);
    int post_errno = errno;

    atomic_fetch_add_explicit(&g_cnt_total, 1u, memory_order_relaxed);

    int sig_idx = lab_trap_sig_index(signum);
    if (sig_idx < 0) {
        atomic_fetch_add_explicit(&g_cnt_non_trap_total, 1u, memory_order_relaxed);
    }

    if (act_in == NULL) {
        atomic_fetch_add_explicit(&g_cnt_query, 1u, memory_order_relaxed);
        if (sig_idx >= 0) {
            atomic_fetch_add_explicit(&g_cnt_per_sig_query[sig_idx], 1u, memory_order_relaxed);
        }
    } else {
        atomic_fetch_add_explicit(&g_cnt_mutate, 1u, memory_order_relaxed);
        if (sig_idx >= 0) {
            atomic_fetch_add_explicit(&g_cnt_per_sig_mutate[sig_idx], 1u, memory_order_relaxed);
        }

        if (((unsigned int)act_in->sa_flags & (unsigned int)SA_SIGINFO) != 0u) {
            uintptr_t fn_addr = lab_fn_to_uptr_siginfo(act_in->sa_sigaction);
            if (lab_is_registered_ext(fn_addr)) {
                atomic_fetch_add_explicit(&g_cnt_mutate_ext, 1u, memory_order_relaxed);
            } else if (fn_addr != 0u) {
                atomic_fetch_add_explicit(&g_cnt_mutate_trap, 1u, memory_order_relaxed);
            } else {
                atomic_fetch_add_explicit(&g_cnt_mutate_other, 1u, memory_order_relaxed);
            }
        } else if (act_in->sa_handler == SIG_DFL) {
            atomic_fetch_add_explicit(&g_cnt_mutate_dfl, 1u, memory_order_relaxed);
        } else if (act_in->sa_handler == SIG_IGN) {
            atomic_fetch_add_explicit(&g_cnt_mutate_ign, 1u, memory_order_relaxed);
        } else {
            uintptr_t fn_addr = lab_fn_to_uptr_plain(act_in->sa_handler);
            if (lab_is_registered_ext(fn_addr)) {
                atomic_fetch_add_explicit(&g_cnt_mutate_ext, 1u, memory_order_relaxed);
            } else {
                atomic_fetch_add_explicit(&g_cnt_mutate_other, 1u, memory_order_relaxed);
            }
        }

#if LAB_HAS_SA_RESTORER_BIT
        if (((unsigned int)act_in->sa_flags & LAB_SA_RESTORER_BIT) != 0u) {
            atomic_fetch_add_explicit(&g_cnt_restorer_on_act, 1u, memory_order_relaxed);
        }
#endif
    }

    if (rc == 0 && oldact != NULL) {
#if LAB_HAS_SA_RESTORER_BIT
        if (((unsigned int)oldact->sa_flags & LAB_SA_RESTORER_BIT) != 0u) {
            atomic_fetch_add_explicit(&g_cnt_restorer_on_oldact, 1u, memory_order_relaxed);
            if (act_in != NULL && ((unsigned int)act_in->sa_flags & LAB_SA_RESTORER_BIT) == 0u) {
                atomic_fetch_add_explicit(&g_cnt_restorer_only_on_oldact, 1u, memory_order_relaxed);
            }
        }
#endif
#if LAB_HAS_GLIBC_SA_RESTORER_FIELD
        if (oldact->sa_restorer != NULL) {
            atomic_fetch_add_explicit(&g_cnt_restorer_ptr_nonzero_oldact, 1u, memory_order_relaxed);
        }
#endif
        if (act_in != NULL && lab_same_handler_slot(act_in, oldact)) {
            atomic_fetch_add_explicit(&g_cnt_redundant_same_handler, 1u, memory_order_relaxed);
#if LAB_HAS_SA_RESTORER_BIT
            unsigned int act_meaningful =
                (unsigned int)act_in->sa_flags & ~LAB_SA_RESTORER_BIT;
            unsigned int old_meaningful =
                (unsigned int)oldact->sa_flags & ~LAB_SA_RESTORER_BIT;
            if (act_meaningful == old_meaningful &&
                (unsigned int)act_in->sa_flags != (unsigned int)oldact->sa_flags) {
                atomic_fetch_add_explicit(
                    &g_cnt_redundant_flags_only_restorer, 1u, memory_order_relaxed);
            }
#endif
        }
    }

    errno = post_errno;
    return rc;
}

void lab_sa_stats_capture(lab_sa_stats_t *out) {
    memset(out, 0, sizeof(*out));
    out->total = atomic_load_explicit(&g_cnt_total, memory_order_relaxed);
    out->query = atomic_load_explicit(&g_cnt_query, memory_order_relaxed);
    out->mutate = atomic_load_explicit(&g_cnt_mutate, memory_order_relaxed);
    out->mutate_trap = atomic_load_explicit(&g_cnt_mutate_trap, memory_order_relaxed);
    out->mutate_ext = atomic_load_explicit(&g_cnt_mutate_ext, memory_order_relaxed);
    out->mutate_dfl = atomic_load_explicit(&g_cnt_mutate_dfl, memory_order_relaxed);
    out->mutate_ign = atomic_load_explicit(&g_cnt_mutate_ign, memory_order_relaxed);
    out->mutate_other = atomic_load_explicit(&g_cnt_mutate_other, memory_order_relaxed);
    out->non_trap_total = atomic_load_explicit(&g_cnt_non_trap_total, memory_order_relaxed);
    for (unsigned int i = 0; i < LAB_TRAP_SIG_COUNT; i++) {
        out->per_sig_query[i] = atomic_load_explicit(&g_cnt_per_sig_query[i], memory_order_relaxed);
        out->per_sig_mutate[i] = atomic_load_explicit(&g_cnt_per_sig_mutate[i], memory_order_relaxed);
    }
    out->restorer_on_act = atomic_load_explicit(&g_cnt_restorer_on_act, memory_order_relaxed);
    out->restorer_on_oldact = atomic_load_explicit(&g_cnt_restorer_on_oldact, memory_order_relaxed);
    out->restorer_only_on_oldact =
        atomic_load_explicit(&g_cnt_restorer_only_on_oldact, memory_order_relaxed);
    out->restorer_ptr_nonzero_oldact =
        atomic_load_explicit(&g_cnt_restorer_ptr_nonzero_oldact, memory_order_relaxed);
    out->redundant_same_handler =
        atomic_load_explicit(&g_cnt_redundant_same_handler, memory_order_relaxed);
    out->redundant_flags_only_restorer =
        atomic_load_explicit(&g_cnt_redundant_flags_only_restorer, memory_order_relaxed);
    out->sa_restorer_mask = LAB_SA_RESTORER_BIT;
#ifdef SA_RESTORER
    out->has_sa_restorer_macro = 1;
#else
    out->has_sa_restorer_macro = 0;
#endif
}

void lab_sa_stats_diff(
    const lab_sa_stats_t *after,
    const lab_sa_stats_t *before,
    lab_sa_stats_t *delta
) {
    memset(delta, 0, sizeof(*delta));
    delta->total = after->total - before->total;
    delta->query = after->query - before->query;
    delta->mutate = after->mutate - before->mutate;
    delta->mutate_trap = after->mutate_trap - before->mutate_trap;
    delta->mutate_ext = after->mutate_ext - before->mutate_ext;
    delta->mutate_dfl = after->mutate_dfl - before->mutate_dfl;
    delta->mutate_ign = after->mutate_ign - before->mutate_ign;
    delta->mutate_other = after->mutate_other - before->mutate_other;
    delta->non_trap_total = after->non_trap_total - before->non_trap_total;
    for (unsigned int i = 0; i < LAB_TRAP_SIG_COUNT; i++) {
        delta->per_sig_query[i] = after->per_sig_query[i] - before->per_sig_query[i];
        delta->per_sig_mutate[i] = after->per_sig_mutate[i] - before->per_sig_mutate[i];
    }
    delta->restorer_on_act = after->restorer_on_act - before->restorer_on_act;
    delta->restorer_on_oldact = after->restorer_on_oldact - before->restorer_on_oldact;
    delta->restorer_only_on_oldact =
        after->restorer_only_on_oldact - before->restorer_only_on_oldact;
    delta->restorer_ptr_nonzero_oldact =
        after->restorer_ptr_nonzero_oldact - before->restorer_ptr_nonzero_oldact;
    delta->redundant_same_handler =
        after->redundant_same_handler - before->redundant_same_handler;
    delta->redundant_flags_only_restorer =
        after->redundant_flags_only_restorer - before->redundant_flags_only_restorer;
    delta->sa_restorer_mask = after->sa_restorer_mask;
    delta->has_sa_restorer_macro = after->has_sa_restorer_macro;
}
