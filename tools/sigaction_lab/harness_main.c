/* SPDX-License-Identifier: MIT */
#define _GNU_SOURCE

#include "lab_proto.h"
#include "sigaction_wrap.h"

#include <errno.h>
#include <limits.h>
#include <pthread.h>
#include <signal.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

/* Exported C ABI of pkg/xb_plugins/dl_host.c (must match package.blood). */
extern uint64_t xb_hot_open(const char *path);
extern uint32_t xb_hot_abi_version(uint64_t lib_handle);
extern uint64_t xb_hot_resolve_on_event(uint64_t lib_handle);
extern int32_t xb_hot_invoke_on_event(uint64_t fn_ptr, uint64_t ctx_handle);
extern int32_t xb_hot_invoke_unguarded(uint64_t fn_ptr, uint64_t ctx_handle);
extern int32_t xb_hot_close(uint64_t lib_handle);
extern uint64_t xb_hot_last_error(uint8_t *out, size_t out_len);

#define LAB_MASK_HUP   (1 << 0)
#define LAB_MASK_USR1  (1 << 1)
#define LAB_MASK_USR2  (1 << 2)
#define LAB_MASK_PIPE  (1 << 3)

#define LAB_TEST_TIMEOUT_SEC   10u
#define LAB_PARENT_GRACE_SEC    5u
#define LAB_CHURN_ITERS       200u
#define LAB_STRESS_WORKERS      4u
#define LAB_STRESS_NORM_ITERS  25u
#define LAB_STRESS_TRAP_ITERS   5u
#define LAB_EXPECTED_MAX_DEPTH 16

typedef struct lab_cfg {
    const char *plugin_path;
    const char *probe_plugin_path;
} lab_cfg_t;

typedef int (*lab_test_fn)(const lab_cfg_t *cfg);

typedef struct lab_test_case {
    const char *name;
    lab_test_fn fn;
} lab_test_case_t;

/* ------------------------------------------------------------------------- */
/* Minimal failure reporting (used inside isolated forked child processes)   */
/* ------------------------------------------------------------------------- */

static const char *g_current_test_name = "";

static int lab_failf(const char *fmt, ...) {
    va_list ap;
    fprintf(stderr, "[FAIL] %s: ", g_current_test_name);
    va_start(ap, fmt);
    vfprintf(stderr, fmt, ap);
    va_end(ap);
    fputc('\n', stderr);
    fflush(stderr);
    return 1;
}

_Static_assert(sizeof(int32_t (*)(uint64_t)) <= sizeof(uint64_t),
               "event callback pointer must fit in uint64_t");

static uint64_t lab_fn_to_u64_event(int32_t (*fn)(uint64_t)) {
    uint64_t v = 0;
    memcpy(&v, &fn, sizeof(fn));
    return v;
}

static const char *lab_sig_name(int sig) {
    switch (sig) {
        case SIGSEGV: return "SIGSEGV";
        case SIGBUS:  return "SIGBUS";
        case SIGFPE:  return "SIGFPE";
        case SIGILL:  return "SIGILL";
        case SIGTRAP: return "SIGTRAP";
        default:      return "UNKNOWN";
    }
}

static void lab_get_last_error(char *buf, size_t cap) {
    if (!buf || cap == 0) {
        return;
    }
    buf[0] = '\0';
    if (cap == 1) {
        return;
    }
    uint64_t n = xb_hot_last_error((uint8_t *)buf, cap - 1u);
    if (n >= cap) {
        n = cap - 1u;
    }
    buf[n] = '\0';
}

static int lab_unblock_trap_and_alarm_sigs(void) {
    sigset_t set;
    sigemptyset(&set);
    for (unsigned int i = 0; i < LAB_TRAP_SIG_COUNT; i++) {
        sigaddset(&set, lab_trap_sig_at(i));
    }
    sigaddset(&set, SIGALRM);
    sigaddset(&set, SIGHUP);
    sigaddset(&set, SIGUSR1);
    sigaddset(&set, SIGUSR2);
    sigaddset(&set, SIGPIPE);
    return pthread_sigmask(SIG_UNBLOCK, &set, NULL);
}

static void lab_make_mask(int bits, sigset_t *out) {
    sigemptyset(out);
    if ((bits & LAB_MASK_HUP) != 0)  sigaddset(out, SIGHUP);
    if ((bits & LAB_MASK_USR1) != 0) sigaddset(out, SIGUSR1);
    if ((bits & LAB_MASK_USR2) != 0) sigaddset(out, SIGUSR2);
    if ((bits & LAB_MASK_PIPE) != 0) sigaddset(out, SIGPIPE);
}

static sig_atomic_t lab_read_cur_mask_bits(void) {
    sigset_t cur;
    sigemptyset(&cur);
    if (pthread_sigmask(SIG_SETMASK, NULL, &cur) != 0) {
        return -1;
    }
    sig_atomic_t bits = 0;
    if (sigismember(&cur, SIGHUP) == 1)  bits |= LAB_MASK_HUP;
    if (sigismember(&cur, SIGUSR1) == 1) bits |= LAB_MASK_USR1;
    if (sigismember(&cur, SIGUSR2) == 1) bits |= LAB_MASK_USR2;
    if (sigismember(&cur, SIGPIPE) == 1) bits |= LAB_MASK_PIPE;
    return bits;
}

/* ------------------------------------------------------------------------- */
/* External signal handlers for chaining & restore tests (async-signal-safe) */
/* ------------------------------------------------------------------------- */

static volatile sig_atomic_t g_ext_hits;
static volatile sig_atomic_t g_ext_which;
static volatile sig_atomic_t g_ext_last_sig;
static volatile sig_atomic_t g_ext_saw_info_nonnull;
static volatile sig_atomic_t g_ext_saw_si_signo_match;
static volatile sig_atomic_t g_ext_saw_ucontext_nonnull;
static volatile sig_atomic_t g_ext_entry_errno;
static volatile sig_atomic_t g_ext_obs_mask_bits;

static void lab_ext_reset(void) {
    g_ext_hits = 0;
    g_ext_which = 0;
    g_ext_last_sig = 0;
    g_ext_saw_info_nonnull = 0;
    g_ext_saw_si_signo_match = 0;
    g_ext_saw_ucontext_nonnull = 0;
    g_ext_entry_errno = 0;
    g_ext_obs_mask_bits = 0;
}

static void lab_ext_siginfo_a(int sig, siginfo_t *info, void *ucontext) {
    int saved = errno;
    g_ext_which = 1;
    g_ext_last_sig = sig;
    g_ext_saw_info_nonnull = (info != NULL) ? 1 : 0;
    g_ext_saw_si_signo_match = (info != NULL && info->si_signo == sig) ? 1 : 0;
    g_ext_saw_ucontext_nonnull = (ucontext != NULL) ? 1 : 0;
    g_ext_entry_errno = saved;
    g_ext_obs_mask_bits = lab_read_cur_mask_bits();
    g_ext_hits = g_ext_hits + 1;
    errno = saved;
}

static void lab_ext_siginfo_b(int sig, siginfo_t *info, void *ucontext) {
    int saved = errno;
    g_ext_which = 2;
    g_ext_last_sig = sig;
    g_ext_saw_info_nonnull = (info != NULL) ? 1 : 0;
    g_ext_saw_si_signo_match = (info != NULL && info->si_signo == sig) ? 1 : 0;
    g_ext_saw_ucontext_nonnull = (ucontext != NULL) ? 1 : 0;
    g_ext_entry_errno = saved;
    g_ext_obs_mask_bits = lab_read_cur_mask_bits();
    g_ext_hits = g_ext_hits + 1;
    errno = saved;
}

static void lab_ext_plain_handler(int sig) {
    int saved = errno;
    g_ext_which = 3;
    g_ext_last_sig = sig;
    g_ext_entry_errno = saved;
    g_ext_obs_mask_bits = lab_read_cur_mask_bits();
    g_ext_hits = g_ext_hits + 1;
    errno = saved;
}

static void lab_register_all_ext_handlers(void) {
    lab_wrap_reset_ext_handlers();
    (void)lab_wrap_register_ext_handler(lab_fn_to_uptr_siginfo(lab_ext_siginfo_a));
    (void)lab_wrap_register_ext_handler(lab_fn_to_uptr_siginfo(lab_ext_siginfo_b));
    (void)lab_wrap_register_ext_handler(lab_fn_to_uptr_plain(lab_ext_plain_handler));
}

static void lab_init_sa_siginfo(
    struct sigaction *sa,
    void (*fn)(int, siginfo_t *, void *),
    int extra_flags,
    int mask_bits
) {
    memset(sa, 0, sizeof(*sa));
    sa->sa_sigaction = fn;
    sa->sa_flags = SA_SIGINFO | extra_flags;
    lab_make_mask(mask_bits, &sa->sa_mask);
}

static void lab_init_sa_plain(
    struct sigaction *sa,
    void (*fn)(int),
    int flags,
    int mask_bits
) {
    memset(sa, 0, sizeof(*sa));
    sa->sa_handler = fn;
    sa->sa_flags = flags & ~SA_SIGINFO;
    lab_make_mask(mask_bits, &sa->sa_mask);
}

static int lab_sigset_limit(void) {
#if defined(NSIG)
    int limit = NSIG;
#elif defined(_NSIG)
    int limit = _NSIG;
#else
    int limit = 65;
#endif
#ifdef SIGRTMAX
    int rtmax = SIGRTMAX;
    if (rtmax > 0 && rtmax < INT_MAX && rtmax + 1 > limit) {
        limit = rtmax + 1;
    }
#endif
    return limit;
}

static int lab_sa_masks_equal(const sigset_t *a, const sigset_t *b, int *out_mismatch_sig) {
#if defined(__linux__) && defined(__GLIBC__)
    if (sigisemptyset(a) && sigisemptyset(b)) {
        return 1;
    }
#endif
    int limit = lab_sigset_limit();
    for (int sig = 1; sig < limit; sig++) {
        if (sig == SIGKILL || sig == SIGSTOP) {
            continue;
        }
        int ma = sigismember(a, sig);
        int mb = sigismember(b, sig);
        if (ma < 0 || mb < 0) {
            continue;
        }
        if (ma != mb) {
            if (out_mismatch_sig) {
                *out_mismatch_sig = sig;
            }
            return 0;
        }
    }
    return 1;
}

static unsigned int lab_sa_meaningful_flags(int flags) {
    return (unsigned int)flags & ~LAB_SA_RESTORER_BIT;
}

#if LAB_HAS_GLIBC_SA_RESTORER_FIELD
_Static_assert(sizeof(void (*)(void)) <= sizeof(uintptr_t),
               "restorer function pointer must fit in uintptr_t");

static uintptr_t lab_fn_to_uptr_restore(void (*fn)(void)) {
    uintptr_t v = 0;
    memcpy(&v, &fn, sizeof(fn));
    return v;
}
#endif

static int lab_assert_sig_semantic_eq(
    int sig,
    const struct sigaction *expected,
    const struct sigaction *actual,
    const char *ctx
) {
    int exp_info = ((unsigned int)expected->sa_flags & (unsigned int)SA_SIGINFO) != 0u;
    int act_info = ((unsigned int)actual->sa_flags & (unsigned int)SA_SIGINFO) != 0u;
    if (exp_info != act_info) {
        return lab_failf("%s: %s SA_SIGINFO mismatch (exp=%d act=%d)",
                         ctx, lab_sig_name(sig), exp_info, act_info);
    }
    if (exp_info) {
        if (actual->sa_sigaction != expected->sa_sigaction) {
            return lab_failf("%s: %s sa_sigaction pointer mismatch", ctx, lab_sig_name(sig));
        }
    } else {
        if (actual->sa_handler != expected->sa_handler) {
            return lab_failf("%s: %s sa_handler pointer mismatch", ctx, lab_sig_name(sig));
        }
    }

    unsigned int exp_flags = lab_sa_meaningful_flags(expected->sa_flags);
    unsigned int act_flags = lab_sa_meaningful_flags(actual->sa_flags);
    if (exp_flags != act_flags) {
        return lab_failf("%s: %s sa_flags mismatch (exp=0x%x act=0x%x, raw_act=0x%x)",
                         ctx, lab_sig_name(sig),
                         exp_flags,
                         act_flags,
                         (unsigned int)actual->sa_flags);
    }

    int bad_sig = 0;
    if (!lab_sa_masks_equal(&expected->sa_mask, &actual->sa_mask, &bad_sig)) {
        return lab_failf("%s: %s sa_mask mismatch at sig=%d", ctx, lab_sig_name(sig), bad_sig);
    }
    return 0;
}

static int lab_readback_sig_verify(
    int sig,
    const struct sigaction *requested,
    struct sigaction *out_installed,
    const char *ctx
) {
    memset(out_installed, 0, sizeof(*out_installed));
    if (lab_raw_sigaction(sig, NULL, out_installed) != 0) {
        return lab_failf("%s: readback %s failed: errno=%d", ctx, lab_sig_name(sig), errno);
    }
    return lab_assert_sig_semantic_eq(sig, requested, out_installed, ctx);
}

static int lab_install_and_readback_sig(
    int sig,
    const struct sigaction *requested,
    struct sigaction *out_installed,
    const char *ctx
) {
    if (lab_raw_sigaction(sig, requested, NULL) != 0) {
        return lab_failf("%s: lab_raw_sigaction(%s) failed: errno=%d",
                         ctx, lab_sig_name(sig), errno);
    }
    return lab_readback_sig_verify(sig, requested, out_installed, ctx);
}

static int lab_install_all_trap_sigs_readback(
    const struct sigaction *requested,
    struct sigaction out_installed[LAB_TRAP_SIG_COUNT],
    const char *ctx
) {
    for (unsigned int i = 0; i < LAB_TRAP_SIG_COUNT; i++) {
        int sig = lab_trap_sig_at(i);
        if (lab_install_and_readback_sig(sig, requested, &out_installed[i], ctx) != 0) {
            return 1;
        }
    }
    return 0;
}

static int lab_assert_sig_matches_exact(
    int sig,
    const struct sigaction *installed,
    const char *ctx
) {
    struct sigaction actual;
    memset(&actual, 0, sizeof(actual));
    if (lab_raw_sigaction(sig, NULL, &actual) != 0) {
        return lab_failf("%s: query %s failed: errno=%d", ctx, lab_sig_name(sig), errno);
    }
    if (lab_assert_sig_semantic_eq(sig, installed, &actual, ctx) != 0) {
        return 1;
    }
    if ((unsigned int)actual.sa_flags != (unsigned int)installed->sa_flags) {
        return lab_failf("%s: %s raw sa_flags drift (exp=0x%x act=0x%x)",
                         ctx, lab_sig_name(sig),
                         (unsigned int)installed->sa_flags,
                         (unsigned int)actual.sa_flags);
    }
#if LAB_HAS_GLIBC_SA_RESTORER_FIELD
    if (actual.sa_restorer != installed->sa_restorer) {
        return lab_failf("%s: %s sa_restorer drift (exp=0x%llx act=0x%llx)",
                         ctx, lab_sig_name(sig),
                         (unsigned long long)lab_fn_to_uptr_restore(installed->sa_restorer),
                         (unsigned long long)lab_fn_to_uptr_restore(actual.sa_restorer));
    }
#endif
    return 0;
}

static int lab_assert_all_trap_sigs_match_exact(
    const struct sigaction installed[LAB_TRAP_SIG_COUNT],
    const char *ctx
) {
    for (unsigned int i = 0; i < LAB_TRAP_SIG_COUNT; i++) {
        if (lab_assert_sig_matches_exact(lab_trap_sig_at(i), &installed[i], ctx) != 0) {
            return 1;
        }
    }
    return 0;
}

/* ------------------------------------------------------------------------- */
/* Deterministic thread synchronization helpers                              */
/* ------------------------------------------------------------------------- */

typedef struct lab_gate {
    pthread_mutex_t mu;
    pthread_cond_t cv;
    int open;
} lab_gate_t;

static int lab_gate_init(lab_gate_t *g) {
    g->open = 0;
    if (pthread_mutex_init(&g->mu, NULL) != 0) {
        return -1;
    }
    if (pthread_cond_init(&g->cv, NULL) != 0) {
        pthread_mutex_destroy(&g->mu);
        return -1;
    }
    return 0;
}

static void lab_gate_destroy(lab_gate_t *g) {
    pthread_cond_destroy(&g->cv);
    pthread_mutex_destroy(&g->mu);
}

static void lab_gate_signal(lab_gate_t *g) {
    pthread_mutex_lock(&g->mu);
    g->open = 1;
    pthread_cond_broadcast(&g->cv);
    pthread_mutex_unlock(&g->mu);
}

static void lab_gate_wait(lab_gate_t *g) {
    pthread_mutex_lock(&g->mu);
    while (!g->open) {
        pthread_cond_wait(&g->cv, &g->mu);
    }
    pthread_mutex_unlock(&g->mu);
}

typedef struct lab_latch {
    pthread_mutex_t mu;
    pthread_cond_t cv;
    int remaining;
} lab_latch_t;

static int lab_latch_init(lab_latch_t *l, int count) {
    l->remaining = count;
    if (pthread_mutex_init(&l->mu, NULL) != 0) {
        return -1;
    }
    if (pthread_cond_init(&l->cv, NULL) != 0) {
        pthread_mutex_destroy(&l->mu);
        return -1;
    }
    return 0;
}

static void lab_latch_destroy(lab_latch_t *l) {
    pthread_cond_destroy(&l->cv);
    pthread_mutex_destroy(&l->mu);
}

static void lab_latch_arrive_and_wait(lab_latch_t *l) {
    pthread_mutex_lock(&l->mu);
    if (l->remaining > 0) {
        l->remaining--;
    }
    if (l->remaining == 0) {
        pthread_cond_broadcast(&l->cv);
    } else {
        while (l->remaining > 0) {
            pthread_cond_wait(&l->cv, &l->mu);
        }
    }
    pthread_mutex_unlock(&l->mu);
}

/* ------------------------------------------------------------------------- */
/* Shared plugin open/resolve helper                                         */
/* ------------------------------------------------------------------------- */

static int lab_open_plugin(const char *path, uint64_t *out_lib, uint64_t *out_fn) {
    char err[256];
    uint64_t lib = xb_hot_open(path);
    if (lib == 0u) {
        lab_get_last_error(err, sizeof(err));
        return lab_failf("xb_hot_open failed: %s", err);
    }
    uint32_t ver = xb_hot_abi_version(lib);
    if (ver != LAB_ABI_VERSION) {
        lab_get_last_error(err, sizeof(err));
        (void)xb_hot_close(lib);
        return lab_failf("xb_hot_abi_version returned 0x%x (expected 0x%x): %s",
                         ver, LAB_ABI_VERSION, err);
    }
    uint64_t fn = xb_hot_resolve_on_event(lib);
    if (fn == 0u) {
        lab_get_last_error(err, sizeof(err));
        (void)xb_hot_close(lib);
        return lab_failf("xb_hot_resolve_on_event failed: %s", err);
    }
    *out_lib = lib;
    *out_fn = fn;
    return 0;
}

static int32_t lab_local_unguarded_cb(uint64_t ctx_handle) {
    lab_event_req_t *req = (lab_event_req_t *)(uintptr_t)ctx_handle;
    req->completed = 1;
    return req->arg_i32;
}

static void lab_print_metrics(
    const char *label,
    uint32_t iters,
    const lab_sa_stats_t *d
) {
    double denom = (iters > 0u) ? (double)iters : 1.0;
    printf(
        "[METRIC] %s: events=%u total=%llu query=%llu mutate=%llu "
        "trap=%llu ext=%llu dfl=%llu ign=%llu other=%llu non_trap=%llu "
        "per_ev_total=%.2f per_ev_query=%.2f per_ev_mutate=%.2f "
        "restorer_macro=%d restorer_mask=0x%x restorer_act=%llu restorer_old=%llu "
        "restorer_only_old=%llu restorer_ptr_nz=%llu "
        "redundant_same=%llu redundant_restorer_only=%llu\n",
        label,
        iters,
        (unsigned long long)d->total,
        (unsigned long long)d->query,
        (unsigned long long)d->mutate,
        (unsigned long long)d->mutate_trap,
        (unsigned long long)d->mutate_ext,
        (unsigned long long)d->mutate_dfl,
        (unsigned long long)d->mutate_ign,
        (unsigned long long)d->mutate_other,
        (unsigned long long)d->non_trap_total,
        (double)d->total / denom,
        (double)d->query / denom,
        (double)d->mutate / denom,
        d->has_sa_restorer_macro,
        d->sa_restorer_mask,
        (unsigned long long)d->restorer_on_act,
        (unsigned long long)d->restorer_on_oldact,
        (unsigned long long)d->restorer_only_on_oldact,
        (unsigned long long)d->restorer_ptr_nonzero_oldact,
        (unsigned long long)d->redundant_same_handler,
        (unsigned long long)d->redundant_flags_only_restorer
    );
    fflush(stdout);
}

/* ------------------------------------------------------------------------- */
/* Group (e): Full lifecycle & actual safe native events                     */
/* ------------------------------------------------------------------------- */

static int test_lifecycle_full(const lab_cfg_t *cfg) {
    char err[256];
    lab_register_all_ext_handlers();

    struct sigaction base;
    struct sigaction installed[LAB_TRAP_SIG_COUNT];
    lab_init_sa_siginfo(&base, lab_ext_siginfo_a, SA_ONSTACK | SA_RESTART, LAB_MASK_USR1);
    if (lab_install_all_trap_sigs_readback(&base, installed, "install lifecycle_full") != 0) {
        return 1;
    }

    if (xb_hot_open("") != 0u) {
        return lab_failf("xb_hot_open(\"\") should fail");
    }
    lab_get_last_error(err, sizeof(err));
    if (err[0] == '\0') {
        return lab_failf("xb_hot_open(\"\") did not set last_error");
    }

    uint64_t lib = 0;
    uint64_t fn = 0;
    if (lab_open_plugin(cfg->plugin_path, &lib, &fn) != 0) {
        return 1;
    }
    lab_get_last_error(err, sizeof(err));
    if (err[0] != '\0') {
        return lab_failf("unexpected error after resolve: %s", err);
    }

    lab_event_req_t req;
    memset(&req, 0, sizeof(req));
    req.mode = LAB_MODE_RETURN;
    req.arg_i32 = 4242;
    int32_t rc = xb_hot_invoke_on_event(fn, (uint64_t)(uintptr_t)&req);
    if (rc != 4242 || !req.completed) {
        return lab_failf("guarded invoke returned %d (expected 4242)", rc);
    }
    lab_get_last_error(err, sizeof(err));
    if (err[0] != '\0') {
        return lab_failf("unexpected error after guarded invoke: %s", err);
    }

    lab_sa_stats_t s0, s1, d;
    memset(&req, 0, sizeof(req));
    req.mode = LAB_MODE_RETURN;
    req.arg_i32 = 7777;
    lab_sa_stats_capture(&s0);
    rc = xb_hot_invoke_unguarded(fn, (uint64_t)(uintptr_t)&req);
    lab_sa_stats_capture(&s1);
    lab_sa_stats_diff(&s1, &s0, &d);
    if (rc != 7777 || !req.completed) {
        return lab_failf("unguarded handle invoke returned %d (expected 7777)", rc);
    }
    if (d.total != 0u) {
        return lab_failf("unguarded handle invoke made %llu sigaction calls (expected 0)",
                         (unsigned long long)d.total);
    }

    memset(&req, 0, sizeof(req));
    req.arg_i32 = 8888;
    uint64_t raw_cb = lab_fn_to_u64_event(lab_local_unguarded_cb);
    lab_sa_stats_capture(&s0);
    rc = xb_hot_invoke_unguarded(raw_cb, (uint64_t)(uintptr_t)&req);
    lab_sa_stats_capture(&s1);
    lab_sa_stats_diff(&s1, &s0, &d);
    if (rc != 8888 || !req.completed) {
        return lab_failf("unguarded raw cb invoke returned %d (expected 8888)", rc);
    }
    if (d.total != 0u) {
        return lab_failf("unguarded raw cb invoke made %llu sigaction calls (expected 0)",
                         (unsigned long long)d.total);
    }

    if (xb_hot_invoke_on_event(0u, (uint64_t)(uintptr_t)&req) != -1) {
        return lab_failf("null fn_handle should return -1");
    }
    lab_get_last_error(err, sizeof(err));
    if (err[0] == '\0') {
        return lab_failf("null fn_handle did not set last_error");
    }
    if (xb_hot_invoke_on_event(fn, 0u) != -1) {
        return lab_failf("null ctx_handle should return -1");
    }
    lab_get_last_error(err, sizeof(err));
    if (err[0] == '\0') {
        return lab_failf("null ctx_handle did not set last_error");
    }

    if (xb_hot_close(lib) != 0) {
        lab_get_last_error(err, sizeof(err));
        return lab_failf("xb_hot_close failed: %s", err);
    }
    if (xb_hot_invoke_on_event(fn, (uint64_t)(uintptr_t)&req) != -1) {
        return lab_failf("invoke after close should return -1");
    }
    lab_get_last_error(err, sizeof(err));
    if (err[0] == '\0') {
        return lab_failf("invoke after close did not set last_error");
    }
    if (xb_hot_close(lib) != -1) {
        return lab_failf("double xb_hot_close should return -1");
    }
    lab_get_last_error(err, sizeof(err));
    if (err[0] == '\0') {
        return lab_failf("double xb_hot_close did not set last_error");
    }
    return lab_assert_all_trap_sigs_match_exact(installed, "end of lifecycle_full");
}

static int test_lifecycle_abi_probe_fallback(const lab_cfg_t *cfg) {
    char err[256];
    lab_register_all_ext_handlers();

    struct sigaction base;
    struct sigaction installed[LAB_TRAP_SIG_COUNT];
    lab_init_sa_siginfo(&base, lab_ext_siginfo_a, SA_ONSTACK | SA_NODEFER,
                        LAB_MASK_USR1 | LAB_MASK_USR2);
    if (lab_install_all_trap_sigs_readback(&base, installed, "install abi probe fallback") != 0) {
        return 1;
    }

    uint64_t lib = xb_hot_open(cfg->probe_plugin_path);
    if (lib == 0u) {
        lab_get_last_error(err, sizeof(err));
        return lab_failf("xb_hot_open(probe) failed: %s", err);
    }

    uint32_t ver = xb_hot_abi_version(lib);
    if (ver != LAB_ABI_VERSION) {
        lab_get_last_error(err, sizeof(err));
        return lab_failf("probe fallback returned 0x%x (expected 0x%x): %s",
                         ver, LAB_ABI_VERSION, err);
    }

    uint64_t fn = xb_hot_resolve_on_event(lib);
    if (fn == 0u) {
        lab_get_last_error(err, sizeof(err));
        return lab_failf("resolve on probe plugin failed: %s", err);
    }

    lab_event_req_t req;
    memset(&req, 0, sizeof(req));
    req.mode = LAB_MODE_RETURN;
    req.arg_i32 = 1234;
    int32_t rc = xb_hot_invoke_on_event(fn, (uint64_t)(uintptr_t)&req);
    if (rc != 1234 || !req.completed) {
        return lab_failf("probe invoke returned %d (expected 1234)", rc);
    }
    if (xb_hot_close(lib) != 0) {
        lab_get_last_error(err, sizeof(err));
        return lab_failf("xb_hot_close(probe) failed: %s", err);
    }
    return lab_assert_all_trap_sigs_match_exact(installed, "end of abi probe fallback");
}

static int test_lifecycle_unguarded_only_zero_sigaction(const lab_cfg_t *cfg) {
    char err[256];
    lab_register_all_ext_handlers();

    struct sigaction base;
    struct sigaction installed[LAB_TRAP_SIG_COUNT];
    lab_init_sa_siginfo(&base, lab_ext_siginfo_a, SA_ONSTACK | SA_NODEFER,
                        LAB_MASK_USR1 | LAB_MASK_USR2);
    if (lab_install_all_trap_sigs_readback(
            &base, installed, "install lifecycle_unguarded_only") != 0) {
        return 1;
    }

    lab_sa_stats_t s0, s1, d;
    lab_sa_stats_capture(&s0);

    uint64_t lib = xb_hot_open(cfg->plugin_path);
    if (lib == 0u) {
        lab_get_last_error(err, sizeof(err));
        return lab_failf("xb_hot_open failed: %s", err);
    }
    uint64_t fn = xb_hot_resolve_on_event(lib);
    if (fn == 0u) {
        lab_get_last_error(err, sizeof(err));
        (void)xb_hot_close(lib);
        return lab_failf("xb_hot_resolve_on_event failed: %s", err);
    }

    lab_event_req_t req;
    for (uint32_t i = 0; i < 5u; i++) {
        memset(&req, 0, sizeof(req));
        req.mode = LAB_MODE_RETURN;
        req.arg_i32 = (int32_t)(300u + i);
        int32_t rc = xb_hot_invoke_unguarded(fn, (uint64_t)(uintptr_t)&req);
        if (rc != (int32_t)(300u + i) || !req.completed) {
            (void)xb_hot_close(lib);
            return lab_failf("unguarded iter %u returned %d", i, rc);
        }
    }

    if (xb_hot_close(lib) != 0) {
        lab_get_last_error(err, sizeof(err));
        return lab_failf("xb_hot_close failed: %s", err);
    }

    lab_sa_stats_capture(&s1);
    lab_sa_stats_diff(&s1, &s0, &d);
    lab_print_metrics("lifecycle_unguarded_only", 5u, &d);

    if (d.total != 0u) {
        return lab_failf("unguarded-only lifecycle made %llu sigaction calls (expected 0)",
                         (unsigned long long)d.total);
    }
    return lab_assert_all_trap_sigs_match_exact(installed, "end of lifecycle_unguarded_only");
}

static int lab_assert_trap_pinned_all(const struct sigaction *ext, int expect_onstack, const char *ctx) {
    for (unsigned int i = 0; i < LAB_TRAP_SIG_COUNT; i++) {
        int sig = lab_trap_sig_at(i);
        struct sigaction cur;
        memset(&cur, 0, sizeof(cur));
        if (lab_raw_sigaction(sig, NULL, &cur) != 0) {
            return lab_failf("%s: query %s failed: errno=%d", ctx, lab_sig_name(sig), errno);
        }
        if ((cur.sa_flags & SA_SIGINFO) == 0) {
            return lab_failf("%s: %s lost SA_SIGINFO while pinned", ctx, lab_sig_name(sig));
        }
        if ((ext->sa_flags & SA_SIGINFO) != 0 && cur.sa_sigaction == ext->sa_sigaction) {
            return lab_failf("%s: %s prematurely restored while lib still open",
                             ctx, lab_sig_name(sig));
        }
#ifdef SA_ONSTACK
        if (expect_onstack >= 0) {
            int has_onstack = (cur.sa_flags & SA_ONSTACK) != 0;
            if (has_onstack != (expect_onstack != 0)) {
                return lab_failf("%s: %s SA_ONSTACK mismatch while pinned (exp=%d act=%d)",
                                 ctx, lab_sig_name(sig), expect_onstack != 0, has_onstack);
            }
        }
#else
        (void)expect_onstack;
#endif
    }
    return 0;
}

static int test_lifecycle_two_libs_pin_and_restore(const lab_cfg_t *cfg) {
    char err[256];
    lab_register_all_ext_handlers();

    struct sigaction base;
    struct sigaction installed[LAB_TRAP_SIG_COUNT];
    lab_init_sa_siginfo(&base, lab_ext_siginfo_a, SA_ONSTACK | SA_NODEFER, LAB_MASK_USR1);
    if (lab_install_all_trap_sigs_readback(&base, installed, "install two_libs") != 0) {
        return 1;
    }

    /* Part 1: two distinct images pin independently until the last closes. */
    uint64_t lib1 = xb_hot_open(cfg->plugin_path);
    uint64_t lib2 = xb_hot_open(cfg->probe_plugin_path);
    if (lib1 == 0u || lib2 == 0u || lib1 == lib2) {
        lab_get_last_error(err, sizeof(err));
        return lab_failf("expected two distinct handles: lib1=%llu lib2=%llu err='%s'",
                         (unsigned long long)lib1, (unsigned long long)lib2, err);
    }

    if (xb_hot_abi_version(lib1) != LAB_ABI_VERSION) {
        lab_get_last_error(err, sizeof(err));
        return lab_failf("lib1 abi_version failed: %s", err);
    }
    if (lab_assert_trap_pinned_all(&base, 1, "after lib1 guarded call") != 0) {
        return 1;
    }

    if (xb_hot_close(lib1) != 0) {
        lab_get_last_error(err, sizeof(err));
        return lab_failf("xb_hot_close(lib1) failed: %s", err);
    }
    if (lab_assert_trap_pinned_all(&base, 1, "after closing lib1 with lib2 still open") != 0) {
        return 1;
    }

    uint64_t fn2 = xb_hot_resolve_on_event(lib2);
    if (fn2 == 0u) {
        lab_get_last_error(err, sizeof(err));
        return lab_failf("resolve lib2 failed: %s", err);
    }
    lab_event_req_t req;
    memset(&req, 0, sizeof(req));
    req.mode = LAB_MODE_RETURN;
    req.arg_i32 = 222;
    lab_sa_stats_t s0, s1, d;
    lab_sa_stats_capture(&s0);
    int32_t rc = xb_hot_invoke_on_event(fn2, (uint64_t)(uintptr_t)&req);
    lab_sa_stats_capture(&s1);
    lab_sa_stats_diff(&s1, &s0, &d);
    if (rc != 222) {
        return lab_failf("lib2 invoke returned %d", rc);
    }
    if (d.total != (uint64_t)LAB_TRAP_SIG_COUNT || d.query != (uint64_t)LAB_TRAP_SIG_COUNT ||
        d.mutate != 0u) {
        return lab_failf("lib2 call expected %u query-only/0 mutate, got total=%llu query=%llu mutate=%llu",
                         LAB_TRAP_SIG_COUNT,
                         (unsigned long long)d.total,
                         (unsigned long long)d.query,
                         (unsigned long long)d.mutate);
    }

    if (xb_hot_close(lib2) != 0) {
        lab_get_last_error(err, sizeof(err));
        return lab_failf("xb_hot_close(lib2) failed: %s", err);
    }
    if (lab_assert_all_trap_sigs_match_exact(installed, "after closing second/last lib") != 0) {
        return 1;
    }

    /* Part 2: same-image deduplication (open_refs 1->2->1->0) pins once. */
    uint64_t lib_a = xb_hot_open(cfg->plugin_path);
    uint64_t lib_b = xb_hot_open(cfg->plugin_path);
    if (lib_a == 0u || lib_b == 0u || lib_a != lib_b) {
        lab_get_last_error(err, sizeof(err));
        return lab_failf("expected deduplicated same-image handle: a=%llu b=%llu err='%s'",
                         (unsigned long long)lib_a, (unsigned long long)lib_b, err);
    }
    if (xb_hot_abi_version(lib_a) != LAB_ABI_VERSION) {
        lab_get_last_error(err, sizeof(err));
        return lab_failf("lib_a abi_version failed: %s", err);
    }
    if (xb_hot_close(lib_a) != 0) {
        lab_get_last_error(err, sizeof(err));
        return lab_failf("xb_hot_close(lib_a) failed: %s", err);
    }
    if (lab_assert_trap_pinned_all(&base, 1, "after closing first dedup ref") != 0) {
        return 1;
    }
    if (xb_hot_close(lib_b) != 0) {
        lab_get_last_error(err, sizeof(err));
        return lab_failf("xb_hot_close(lib_b) failed: %s", err);
    }
    return lab_assert_all_trap_sigs_match_exact(installed, "after closing final dedup ref");
}

/* ------------------------------------------------------------------------- */
/* Group (a): Install churn & SA_RESTORER metadata invariance                */
/* ------------------------------------------------------------------------- */

static int run_churn_baseline(
    const lab_cfg_t *cfg,
    const char *label,
    const struct sigaction *base
) {
    struct sigaction installed[LAB_TRAP_SIG_COUNT];
    if (lab_install_all_trap_sigs_readback(base, installed, label) != 0) {
        return 1;
    }

    char err[256];
    uint64_t lib = xb_hot_open(cfg->plugin_path);
    if (lib == 0u) {
        lab_get_last_error(err, sizeof(err));
        return lab_failf("%s: xb_hot_open failed: %s", label, err);
    }
    /* Skip xb_hot_abi_version (which runs guarded) so warmup measures the true
     * first lazy trap-handler install. */
    uint64_t fn = xb_hot_resolve_on_event(lib);
    if (fn == 0u) {
        lab_get_last_error(err, sizeof(err));
        (void)xb_hot_close(lib);
        return lab_failf("%s: xb_hot_resolve_on_event failed: %s", label, err);
    }

    lab_event_req_t req;
    memset(&req, 0, sizeof(req));
    req.mode = LAB_MODE_RETURN;
    req.arg_i32 = 314;

    lab_sa_stats_t w0, w1, wd;
    lab_sa_stats_capture(&w0);
    int32_t rc = xb_hot_invoke_on_event(fn, (uint64_t)(uintptr_t)&req);
    lab_sa_stats_capture(&w1);
    lab_sa_stats_diff(&w1, &w0, &wd);
    if (rc != 314) {
        return lab_failf("warmup returned %d (expected 314)", rc);
    }

    char warm_label[96];
    snprintf(warm_label, sizeof(warm_label), "%s_warmup", label);
    lab_print_metrics(warm_label, 1u, &wd);
    if (wd.total != (uint64_t)(2u * LAB_TRAP_SIG_COUNT) ||
        wd.query != (uint64_t)LAB_TRAP_SIG_COUNT ||
        wd.mutate != (uint64_t)LAB_TRAP_SIG_COUNT ||
        wd.mutate_trap != (uint64_t)LAB_TRAP_SIG_COUNT) {
        return lab_failf("%s warmup expected 10 (5 query + 5 trap install), got total=%llu query=%llu mutate=%llu trap=%llu",
                         label,
                         (unsigned long long)wd.total,
                         (unsigned long long)wd.query,
                         (unsigned long long)wd.mutate,
                         (unsigned long long)wd.mutate_trap);
    }

#ifdef SA_ONSTACK
    int expect_onstack = (base->sa_flags & SA_ONSTACK) != 0 ? 1 : 0;
#else
    int expect_onstack = -1;
#endif
    if (lab_assert_trap_pinned_all(base, expect_onstack, label) != 0) {
        return 1;
    }

    lab_sa_stats_t s0, s1, d;
    lab_sa_stats_capture(&s0);
    for (uint32_t i = 0; i < LAB_CHURN_ITERS; i++) {
        req.completed = 0;
        req.arg_i32 = (int32_t)(1000u + i);
        rc = xb_hot_invoke_on_event(fn, (uint64_t)(uintptr_t)&req);
        if (rc != (int32_t)(1000u + i) || !req.completed) {
            return lab_failf("iter %u returned %d (expected %u)", i, rc, 1000u + i);
        }
    }
    lab_sa_stats_capture(&s1);
    lab_sa_stats_diff(&s1, &s0, &d);
    lab_print_metrics(label, LAB_CHURN_ITERS, &d);

    lab_sa_stats_t c0, c1, cd;
    lab_sa_stats_capture(&c0);
    if (xb_hot_close(lib) != 0) {
        return lab_failf("%s: xb_hot_close failed", label);
    }
    lab_sa_stats_capture(&c1);
    lab_sa_stats_diff(&c1, &c0, &cd);
    char close_label[96];
    snprintf(close_label, sizeof(close_label), "%s_close", label);
    lab_print_metrics(close_label, 1u, &cd);

    if (lab_assert_all_trap_sigs_match_exact(installed, label) != 0) {
        return 1;
    }
    if (d.non_trap_total != 0u) {
        return lab_failf("%s: unexpected non-trap sigaction calls=%llu",
                         label, (unsigned long long)d.non_trap_total);
    }
    if (d.redundant_same_handler != 0u) {
        return lab_failf("%s: redundant same-handler reinstalls=%llu",
                         label, (unsigned long long)d.redundant_same_handler);
    }
    if (d.redundant_flags_only_restorer != 0u) {
        return lab_failf("%s: SA_RESTORER-only redundant reinstalls=%llu",
                         label, (unsigned long long)d.redundant_flags_only_restorer);
    }
    uint64_t exp_queries = (uint64_t)LAB_TRAP_SIG_COUNT * LAB_CHURN_ITERS;
    if (d.total != exp_queries || d.query != exp_queries || d.mutate != 0u || d.mutate_trap != 0u) {
        return lab_failf("%s: expected %llu query-only / 0 mutate, got total=%llu query=%llu mutate=%llu trap=%llu",
                         label,
                         (unsigned long long)exp_queries,
                         (unsigned long long)d.total,
                         (unsigned long long)d.query,
                         (unsigned long long)d.mutate,
                         (unsigned long long)d.mutate_trap);
    }
    if (cd.total != (uint64_t)(2u * LAB_TRAP_SIG_COUNT) ||
        cd.query != (uint64_t)LAB_TRAP_SIG_COUNT ||
        cd.mutate != (uint64_t)LAB_TRAP_SIG_COUNT) {
        return lab_failf("%s close expected 10 (5 query + 5 restore), got total=%llu query=%llu mutate=%llu",
                         label,
                         (unsigned long long)cd.total,
                         (unsigned long long)cd.query,
                         (unsigned long long)cd.mutate);
    }
    return 0;
}

static int test_churn_dfl_200(const lab_cfg_t *cfg) {
    lab_register_all_ext_handlers();
    struct sigaction base;
    lab_init_sa_plain(&base, SIG_DFL, 0, 0);
    return run_churn_baseline(cfg, "churn_dfl_200", &base);
}

static int test_churn_sa_handler_200(const lab_cfg_t *cfg) {
    lab_register_all_ext_handlers();
    struct sigaction base;
    lab_init_sa_plain(&base, lab_ext_plain_handler, SA_RESTART, LAB_MASK_USR1 | LAB_MASK_HUP);
    return run_churn_baseline(cfg, "churn_sa_handler_200", &base);
}

static int test_churn_sa_siginfo_200(const lab_cfg_t *cfg) {
    lab_register_all_ext_handlers();
    struct sigaction base;
    lab_init_sa_siginfo(&base, lab_ext_siginfo_a, SA_ONSTACK | SA_NODEFER,
                        LAB_MASK_USR1 | LAB_MASK_USR2 | LAB_MASK_PIPE);
    return run_churn_baseline(cfg, "churn_sa_siginfo_200", &base);
}

typedef struct snap_pair {
    lab_sa_stats_t before;
    lab_sa_stats_t after;
} snap_pair_t;

static void lab_snap_begin(void *user) {
    snap_pair_t *sp = (snap_pair_t *)user;
    lab_sa_stats_capture(&sp->before);
}

static void lab_snap_end(void *user) {
    snap_pair_t *sp = (snap_pair_t *)user;
    lab_sa_stats_capture(&sp->after);
}

static int test_churn_nested_inner_200(const lab_cfg_t *cfg) {
    lab_register_all_ext_handlers();
    struct sigaction base;
    struct sigaction installed[LAB_TRAP_SIG_COUNT];
    lab_init_sa_siginfo(&base, lab_ext_siginfo_a, SA_ONSTACK, LAB_MASK_USR1);
    if (lab_install_all_trap_sigs_readback(&base, installed, "install churn_nested_inner_200") != 0) {
        return 1;
    }

    uint64_t lib = 0;
    uint64_t fn = 0;
    if (lab_open_plugin(cfg->plugin_path, &lib, &fn) != 0) {
        return 1;
    }

    lab_event_req_t inner;
    memset(&inner, 0, sizeof(inner));
    inner.mode = LAB_MODE_RETURN;
    inner.arg_i32 = 2026;

    snap_pair_t sp;
    memset(&sp, 0, sizeof(sp));

    lab_event_req_t outer;
    memset(&outer, 0, sizeof(outer));
    outer.mode = LAB_MODE_NESTED_CHURN;
    outer.arg_i32 = 2026;
    outer.iterations = LAB_CHURN_ITERS;
    outer.invoke_cb = xb_hot_invoke_on_event;
    outer.target_fn_handle = fn;
    outer.nested_ctx_handle = (uint64_t)(uintptr_t)&inner;
    outer.snap_begin = lab_snap_begin;
    outer.snap_end = lab_snap_end;
    outer.hook_user = &sp;

    int32_t rc = xb_hot_invoke_on_event(fn, (uint64_t)(uintptr_t)&outer);
    if (rc != 2026 || !outer.completed) {
        return lab_failf("nested churn outer returned %d (nested_rc=%d)", rc, (int)outer.nested_rc);
    }

    lab_sa_stats_t d;
    lab_sa_stats_diff(&sp.after, &sp.before, &d);
    lab_print_metrics("churn_nested_inner_200", LAB_CHURN_ITERS, &d);

    if (d.total != 0u) {
        return lab_failf("nested inner guarded calls made %llu sigaction calls (expected 0)",
                         (unsigned long long)d.total);
    }
    (void)xb_hot_close(lib);
    return lab_assert_all_trap_sigs_match_exact(installed, "end of churn_nested_inner_200");
}

static int test_churn_unguarded_200(const lab_cfg_t *cfg) {
    lab_register_all_ext_handlers();
    uint64_t lib = 0;
    uint64_t fn = 0;
    if (lab_open_plugin(cfg->plugin_path, &lib, &fn) != 0) {
        return 1;
    }

    lab_event_req_t req;
    memset(&req, 0, sizeof(req));
    req.mode = LAB_MODE_RETURN;
    uint64_t raw_cb = lab_fn_to_u64_event(lab_local_unguarded_cb);

    lab_sa_stats_t s0, s1, d;
    lab_sa_stats_capture(&s0);
    for (uint32_t i = 0; i < LAB_CHURN_ITERS; i++) {
        req.completed = 0;
        req.arg_i32 = (int32_t)(500u + i);
        uint64_t target = ((i & 1u) == 0u) ? fn : raw_cb;
        int32_t rc = xb_hot_invoke_unguarded(target, (uint64_t)(uintptr_t)&req);
        if (rc != (int32_t)(500u + i) || !req.completed) {
            return lab_failf("unguarded iter %u returned %d", i, rc);
        }
    }
    lab_sa_stats_capture(&s1);
    lab_sa_stats_diff(&s1, &s0, &d);
    lab_print_metrics("churn_unguarded_200", LAB_CHURN_ITERS, &d);

    if (d.total != 0u) {
        return lab_failf("unguarded loop made %llu sigaction calls (expected 0)",
                         (unsigned long long)d.total);
    }
    (void)xb_hot_close(lib);
    return 0;
}

static int test_sa_restorer_invariance(const lab_cfg_t *cfg) {
    lab_register_all_ext_handlers();

    struct sigaction minimal;
    lab_init_sa_siginfo(&minimal, lab_ext_siginfo_a, 0, LAB_MASK_USR1);
    if (run_churn_baseline(cfg, "restorer_minimal_200", &minimal) != 0) {
        return 1;
    }

    struct sigaction rich;
    struct sigaction rich_installed[LAB_TRAP_SIG_COUNT];
    lab_init_sa_siginfo(&rich, lab_ext_siginfo_a,
                        SA_ONSTACK | SA_NODEFER | SA_RESTART,
                        LAB_MASK_HUP | LAB_MASK_USR1 | LAB_MASK_USR2);
    if (lab_install_all_trap_sigs_readback(
            &rich, rich_installed, "install sa_restorer_invariance rich") != 0) {
        return 1;
    }

    uint64_t lib = 0;
    uint64_t fn = 0;
    if (lab_open_plugin(cfg->plugin_path, &lib, &fn) != 0) {
        return 1;
    }

    lab_event_req_t req;
    memset(&req, 0, sizeof(req));
    req.mode = LAB_MODE_RETURN;
    req.arg_i32 = 99;
    if (xb_hot_invoke_on_event(fn, (uint64_t)(uintptr_t)&req) != 99) {
        return lab_failf("single guarded call failed");
    }
    if (lab_assert_trap_pinned_all(&rich, 1, "after 1 guarded call with SA_ONSTACK") != 0) {
        return 1;
    }

    lab_sa_stats_t s0, s1, d;
    lab_sa_stats_capture(&s0);
    for (uint32_t i = 0; i < 20u; i++) {
        if (xb_hot_invoke_on_event(fn, (uint64_t)(uintptr_t)&req) != 99) {
            return lab_failf("repeated guarded call %u failed", i);
        }
    }

    req.mode = LAB_MODE_RAISE;
    req.sig = SIGSEGV;
    req.arg_i32 = 1;
    int32_t rc = xb_hot_invoke_on_event(fn, (uint64_t)(uintptr_t)&req);
    if (rc != -100 - SIGSEGV) {
        return lab_failf("guarded raise(SIGSEGV) returned %d (expected %d)",
                         rc, -100 - SIGSEGV);
    }
    lab_sa_stats_capture(&s1);
    lab_sa_stats_diff(&s1, &s0, &d);
    lab_print_metrics("sa_restorer_invariance", 21u, &d);

    uint64_t exp_q = (uint64_t)LAB_TRAP_SIG_COUNT * 21u;
    if (d.total != exp_q || d.query != exp_q || d.mutate != 0u ||
        d.redundant_same_handler != 0u || d.redundant_flags_only_restorer != 0u) {
        return lab_failf("sa_restorer_invariance expected %llu query-only/0 mutate, got total=%llu query=%llu mutate=%llu same=%llu restorer_only=%llu",
                         (unsigned long long)exp_q,
                         (unsigned long long)d.total,
                         (unsigned long long)d.query,
                         (unsigned long long)d.mutate,
                         (unsigned long long)d.redundant_same_handler,
                         (unsigned long long)d.redundant_flags_only_restorer);
    }
#if defined(__linux__) && defined(__GLIBC__) && defined(__x86_64__)
    if (d.restorer_on_oldact != exp_q || d.restorer_ptr_nonzero_oldact != exp_q) {
        return lab_failf(
            "sa_restorer_invariance expected restorer observability %llu/%llu, got old=%llu ptr_nz=%llu",
            (unsigned long long)exp_q,
            (unsigned long long)exp_q,
            (unsigned long long)d.restorer_on_oldact,
            (unsigned long long)d.restorer_ptr_nonzero_oldact);
    }
#endif
    if (xb_hot_close(lib) != 0) {
        return lab_failf("xb_hot_close failed");
    }
    return lab_assert_all_trap_sigs_match_exact(
        rich_installed, "after close following trapped SIGSEGV");
}

/* ------------------------------------------------------------------------- */
/* Group (b): Safe signal handling & chaining (raise / pthread_kill ONLY)    */
/* ------------------------------------------------------------------------- */

static int test_trap_all_5_raise_and_recover(const lab_cfg_t *cfg) {
    char err[256];
    char expect_num[32];
    lab_register_all_ext_handlers();

    struct sigaction base;
    struct sigaction installed[LAB_TRAP_SIG_COUNT];
    lab_init_sa_siginfo(&base, lab_ext_siginfo_a, SA_ONSTACK | SA_NODEFER, LAB_MASK_USR1);
    if (lab_install_all_trap_sigs_readback(
            &base, installed, "install trap_all_5_raise_and_recover") != 0) {
        return 1;
    }

    uint64_t lib = 0;
    uint64_t fn = 0;
    if (lab_open_plugin(cfg->plugin_path, &lib, &fn) != 0) {
        return 1;
    }

    for (unsigned int i = 0; i < LAB_TRAP_SIG_COUNT; i++) {
        int sig = lab_trap_sig_at(i);
        lab_event_req_t req;
        memset(&req, 0, sizeof(req));
        req.mode = LAB_MODE_RAISE;
        req.sig = sig;
        req.arg_i32 = 123;

        int32_t rc = xb_hot_invoke_on_event(fn, (uint64_t)(uintptr_t)&req);
        if (rc != -100 - sig) {
            return lab_failf("raise(%s) returned %d (expected %d)",
                             lab_sig_name(sig), rc, -100 - sig);
        }
        if (req.completed) {
            return lab_failf("raise(%s) unexpectedly completed past raise", lab_sig_name(sig));
        }

        lab_get_last_error(err, sizeof(err));
        snprintf(expect_num, sizeof(expect_num), "sig=%d", sig);
        if (strstr(err, lab_sig_name(sig)) == NULL || strstr(err, expect_num) == NULL) {
            return lab_failf("raise(%s) last_error mismatch: '%s'", lab_sig_name(sig), err);
        }

        memset(&req, 0, sizeof(req));
        req.mode = LAB_MODE_RETURN;
        req.arg_i32 = 1000 + sig;
        rc = xb_hot_invoke_on_event(fn, (uint64_t)(uintptr_t)&req);
        if (rc != 1000 + sig || !req.completed) {
            return lab_failf("recovery after %s returned %d (expected %d)",
                             lab_sig_name(sig), rc, 1000 + sig);
        }
        lab_get_last_error(err, sizeof(err));
        if (err[0] != '\0') {
            return lab_failf("recovery after %s left error '%s'", lab_sig_name(sig), err);
        }
    }

    static const int pk_sigs[] = { SIGSEGV, SIGTRAP };
    for (size_t i = 0; i < sizeof(pk_sigs) / sizeof(pk_sigs[0]); i++) {
        int sig = pk_sigs[i];
        lab_event_req_t req;
        memset(&req, 0, sizeof(req));
        req.mode = LAB_MODE_PTHREAD_KILL;
        req.sig = sig;
        req.arg_i32 = 456;
        int32_t rc = xb_hot_invoke_on_event(fn, (uint64_t)(uintptr_t)&req);
        if (rc != -100 - sig) {
            return lab_failf("pthread_kill(%s) returned %d (expected %d)",
                             lab_sig_name(sig), rc, -100 - sig);
        }
        lab_get_last_error(err, sizeof(err));
        if (strstr(err, lab_sig_name(sig)) == NULL) {
            return lab_failf("pthread_kill(%s) last_error mismatch: '%s'",
                             lab_sig_name(sig), err);
        }
    }

    (void)xb_hot_close(lib);
    return lab_assert_all_trap_sigs_match_exact(installed, "end of trap_all_5_raise_and_recover");
}

static int test_trap_nested_inner_and_outer(const lab_cfg_t *cfg) {
    char err[256];
    lab_register_all_ext_handlers();

    struct sigaction base;
    struct sigaction installed[LAB_TRAP_SIG_COUNT];
    lab_init_sa_siginfo(&base, lab_ext_siginfo_a, SA_ONSTACK, LAB_MASK_USR1);
    if (lab_install_all_trap_sigs_readback(
            &base, installed, "install trap_nested_inner_and_outer") != 0) {
        return 1;
    }

    uint64_t lib = 0;
    uint64_t fn = 0;
    if (lab_open_plugin(cfg->plugin_path, &lib, &fn) != 0) {
        return 1;
    }

    /* Inner traps on SIGBUS; outer receives -100-SIGBUS and completes normally. */
    lab_event_req_t inner;
    memset(&inner, 0, sizeof(inner));
    inner.mode = LAB_MODE_RAISE;
    inner.sig = SIGBUS;
    inner.arg_i32 = 1;

    lab_event_req_t outer;
    memset(&outer, 0, sizeof(outer));
    outer.mode = LAB_MODE_NESTED_INVOKE;
    outer.sub_mode = LAB_MODE_RETURN;
    outer.arg_i32 = 5555;
    outer.invoke_cb = xb_hot_invoke_on_event;
    outer.target_fn_handle = fn;
    outer.nested_ctx_handle = (uint64_t)(uintptr_t)&inner;

    int32_t rc = xb_hot_invoke_on_event(fn, (uint64_t)(uintptr_t)&outer);
    if (rc != 5555 || !outer.completed || outer.nested_rc != -100 - SIGBUS) {
        return lab_failf("nested inner-trap failed: rc=%d completed=%d nested_rc=%d",
                         rc, (int)outer.completed, (int)outer.nested_rc);
    }
    lab_get_last_error(err, sizeof(err));
    if (strstr(err, "SIGBUS") == NULL) {
        return lab_failf("nested inner-trap lost SIGBUS last_error: '%s'", err);
    }

    /* Inner returns normally; outer traps on SIGFPE. */
    memset(&inner, 0, sizeof(inner));
    inner.mode = LAB_MODE_RETURN;
    inner.arg_i32 = 333;

    memset(&outer, 0, sizeof(outer));
    outer.mode = LAB_MODE_NESTED_INVOKE;
    outer.sub_mode = LAB_MODE_RAISE;
    outer.sig = SIGFPE;
    outer.arg_i32 = 6666;
    outer.invoke_cb = xb_hot_invoke_on_event;
    outer.target_fn_handle = fn;
    outer.nested_ctx_handle = (uint64_t)(uintptr_t)&inner;

    rc = xb_hot_invoke_on_event(fn, (uint64_t)(uintptr_t)&outer);
    if (rc != -100 - SIGFPE || outer.completed || outer.nested_rc != 333) {
        return lab_failf("nested outer-trap failed: rc=%d completed=%d nested_rc=%d",
                         rc, (int)outer.completed, (int)outer.nested_rc);
    }
    lab_get_last_error(err, sizeof(err));
    if (strstr(err, "SIGFPE") == NULL) {
        return lab_failf("nested outer-trap last_error mismatch: '%s'", err);
    }

    (void)xb_hot_close(lib);
    return lab_assert_all_trap_sigs_match_exact(installed, "end of trap_nested_inner_and_outer");
}

static int test_trap_max_depth_16_and_overflow(const lab_cfg_t *cfg) {
    char err[256];
    lab_register_all_ext_handlers();

    struct sigaction base;
    struct sigaction installed[LAB_TRAP_SIG_COUNT];
    lab_init_sa_siginfo(&base, lab_ext_siginfo_a, SA_ONSTACK, LAB_MASK_USR1);
    if (lab_install_all_trap_sigs_readback(
            &base, installed, "install trap_max_depth_16_and_overflow") != 0) {
        return 1;
    }

    uint64_t lib = 0;
    uint64_t fn = 0;
    if (lab_open_plugin(cfg->plugin_path, &lib, &fn) != 0) {
        return 1;
    }

    volatile sig_atomic_t entered_count = 0;
    lab_event_req_t req;
    memset(&req, 0, sizeof(req));
    req.mode = LAB_MODE_RECURSE_DEPTH;
    req.sub_mode = LAB_MODE_RETURN;
    req.arg_i32 = 42;
    req.remaining_depth = LAB_EXPECTED_MAX_DEPTH;
    req.invoke_cb = xb_hot_invoke_on_event;
    req.target_fn_handle = fn;
    req.entered_count = &entered_count;

    int32_t rc = xb_hot_invoke_on_event(fn, (uint64_t)(uintptr_t)&req);
    if (rc != 42 || entered_count != LAB_EXPECTED_MAX_DEPTH) {
        return lab_failf("depth=%d failed: rc=%d entered=%d",
                         LAB_EXPECTED_MAX_DEPTH, rc, (int)entered_count);
    }

    entered_count = 0;
    memset(&req, 0, sizeof(req));
    req.mode = LAB_MODE_RECURSE_DEPTH;
    req.sub_mode = LAB_MODE_RETURN;
    req.arg_i32 = 42;
    req.remaining_depth = LAB_EXPECTED_MAX_DEPTH + 1;
    req.invoke_cb = xb_hot_invoke_on_event;
    req.target_fn_handle = fn;
    req.entered_count = &entered_count;

    rc = xb_hot_invoke_on_event(fn, (uint64_t)(uintptr_t)&req);
    if (rc != -100 || entered_count != LAB_EXPECTED_MAX_DEPTH || !req.completed) {
        return lab_failf("depth overflow failed: rc=%d entered=%d completed=%d",
                         rc, (int)entered_count, (int)req.completed);
    }
    lab_get_last_error(err, sizeof(err));
    if (strstr(err, "depth") == NULL) {
        return lab_failf("depth overflow last_error mismatch: '%s'", err);
    }

    (void)xb_hot_close(lib);
    return lab_assert_all_trap_sigs_match_exact(installed, "end of trap_max_depth_16_and_overflow");
}

typedef struct sync_guard_ctx {
    lab_gate_t entered;
    lab_gate_t proceed;
} sync_guard_ctx_t;

static void lab_sync_on_enter(void *user) {
    sync_guard_ctx_t *sc = (sync_guard_ctx_t *)user;
    lab_gate_signal(&sc->entered);
}

static void lab_sync_wait_proceed(void *user) {
    sync_guard_ctx_t *sc = (sync_guard_ctx_t *)user;
    lab_gate_wait(&sc->proceed);
}

typedef struct guard_thread_arg {
    uint64_t fn;
    lab_event_req_t req;
    int32_t rc;
    char err[256];
} guard_thread_arg_t;

static void *lab_guard_thread_main(void *arg) {
    guard_thread_arg_t *ga = (guard_thread_arg_t *)arg;
    (void)lab_unblock_trap_and_alarm_sigs();
    ga->rc = xb_hot_invoke_on_event(ga->fn, (uint64_t)(uintptr_t)&ga->req);
    lab_get_last_error(ga->err, sizeof(ga->err));
    return NULL;
}

typedef struct unguarded_sig_arg {
    int sig_list[LAB_TRAP_SIG_COUNT];
    size_t sig_count;
    int expect_handler_kind; /* 0 = ignore, 1 = siginfo, 2 = plain */
    int expect_which;
    int expect_mask_bits;
    int fail;
    char msg[256];
} unguarded_sig_arg_t;

static void *lab_unguarded_sig_worker(void *arg) {
    unguarded_sig_arg_t *ua = (unguarded_sig_arg_t *)arg;
    (void)lab_unblock_trap_and_alarm_sigs();
    ua->fail = 0;

    for (size_t i = 0; i < ua->sig_count; i++) {
        int sig = ua->sig_list[i];
        lab_ext_reset();
        errno = EINVAL;
        int krc = pthread_kill(pthread_self(), sig);
        int post_errno = errno;
        if (krc != 0) {
            ua->fail = 1;
            snprintf(ua->msg, sizeof(ua->msg), "pthread_kill(%s) err=%d", lab_sig_name(sig), krc);
            return NULL;
        }
        if (post_errno != EINVAL) {
            ua->fail = 1;
            snprintf(ua->msg, sizeof(ua->msg), "%s post_errno=%d (expected EINVAL=%d)",
                     lab_sig_name(sig), post_errno, EINVAL);
            return NULL;
        }
        if (ua->expect_handler_kind == 0) {
            if (g_ext_hits != 0) {
                ua->fail = 1;
                snprintf(ua->msg, sizeof(ua->msg), "%s SIG_IGN unexpectedly hit handler",
                         lab_sig_name(sig));
                return NULL;
            }
            continue;
        }
        if (g_ext_hits != 1 || g_ext_which != ua->expect_which || g_ext_last_sig != sig) {
            ua->fail = 1;
            snprintf(ua->msg, sizeof(ua->msg),
                     "%s chain mismatch hits=%d which=%d (exp %d) last_sig=%d",
                     lab_sig_name(sig), (int)g_ext_hits, (int)g_ext_which,
                     ua->expect_which, (int)g_ext_last_sig);
            return NULL;
        }
        if (g_ext_entry_errno != EINVAL) {
            ua->fail = 1;
            snprintf(ua->msg, sizeof(ua->msg), "%s entry_errno=%d (expected EINVAL=%d)",
                     lab_sig_name(sig), (int)g_ext_entry_errno, EINVAL);
            return NULL;
        }
        if ((g_ext_obs_mask_bits & ua->expect_mask_bits) != ua->expect_mask_bits) {
            ua->fail = 1;
            snprintf(ua->msg, sizeof(ua->msg), "%s obs_mask=0x%x missing exp=0x%x",
                     lab_sig_name(sig), (int)g_ext_obs_mask_bits, ua->expect_mask_bits);
            return NULL;
        }
        if (ua->expect_handler_kind == 1) {
            if (!g_ext_saw_info_nonnull || !g_ext_saw_si_signo_match || !g_ext_saw_ucontext_nonnull) {
                ua->fail = 1;
                snprintf(ua->msg, sizeof(ua->msg),
                         "%s siginfo metadata invalid info=%d match=%d uctx=%d",
                         lab_sig_name(sig), (int)g_ext_saw_info_nonnull,
                         (int)g_ext_saw_si_signo_match, (int)g_ext_saw_ucontext_nonnull);
                return NULL;
            }
        }
    }
    return NULL;
}

static int run_chain_unguarded_test(
    const lab_cfg_t *cfg,
    const struct sigaction *base,
    int expect_handler_kind,
    int expect_which,
    int expect_mask_bits,
    const char *label
) {
    struct sigaction installed[LAB_TRAP_SIG_COUNT];
    if (lab_install_all_trap_sigs_readback(base, installed, label) != 0) {
        return 1;
    }

    uint64_t lib = 0;
    uint64_t fn = 0;
    if (lab_open_plugin(cfg->plugin_path, &lib, &fn) != 0) {
        return 1;
    }

    sync_guard_ctx_t sc;
    if (lab_gate_init(&sc.entered) != 0 || lab_gate_init(&sc.proceed) != 0) {
        return lab_failf("gate init failed");
    }

    guard_thread_arg_t ga;
    memset(&ga, 0, sizeof(ga));
    ga.fn = fn;
    ga.req.mode = LAB_MODE_BARRIER_SYNC;
    ga.req.sub_mode = LAB_MODE_RETURN;
    ga.req.arg_i32 = 4040;
    ga.req.on_enter = lab_sync_on_enter;
    ga.req.wait_proceed = lab_sync_wait_proceed;
    ga.req.hook_user = &sc;

    pthread_t gtid;
    int prc = pthread_create(&gtid, NULL, lab_guard_thread_main, &ga);
    if (prc != 0) {
        return lab_failf("pthread_create(guard) failed: %d", prc);
    }

    lab_gate_wait(&sc.entered);

    unguarded_sig_arg_t ua;
    memset(&ua, 0, sizeof(ua));
    for (unsigned int i = 0; i < LAB_TRAP_SIG_COUNT; i++) {
        ua.sig_list[i] = lab_trap_sig_at(i);
    }
    ua.sig_count = LAB_TRAP_SIG_COUNT;
    ua.expect_handler_kind = expect_handler_kind;
    ua.expect_which = expect_which;
    ua.expect_mask_bits = expect_mask_bits;

    pthread_t wtid;
    prc = pthread_create(&wtid, NULL, lab_unguarded_sig_worker, &ua);
    if (prc != 0) {
        lab_gate_signal(&sc.proceed);
        (void)pthread_join(gtid, NULL);
        return lab_failf("pthread_create(worker) failed: %d", prc);
    }

    (void)pthread_join(wtid, NULL);
    lab_gate_signal(&sc.proceed);
    (void)pthread_join(gtid, NULL);

    lab_gate_destroy(&sc.entered);
    lab_gate_destroy(&sc.proceed);

    if (ua.fail) {
        return lab_failf("%s", ua.msg);
    }
    if (ga.rc != 4040 || ga.err[0] != '\0') {
        return lab_failf("guard thread failed: rc=%d err='%s'", ga.rc, ga.err);
    }
    (void)xb_hot_close(lib);
    return lab_assert_all_trap_sigs_match_exact(installed, label);
}

static int test_chain_unguarded_siginfo(const lab_cfg_t *cfg) {
    lab_register_all_ext_handlers();
    struct sigaction base;
    lab_init_sa_siginfo(&base, lab_ext_siginfo_a, SA_ONSTACK | SA_NODEFER,
                        LAB_MASK_USR1 | LAB_MASK_USR2);
    return run_chain_unguarded_test(
        cfg, &base, 1, 1, LAB_MASK_USR1 | LAB_MASK_USR2, "end of chain_unguarded_siginfo");
}

static int test_chain_unguarded_sa_handler(const lab_cfg_t *cfg) {
    lab_register_all_ext_handlers();
    struct sigaction base;
    lab_init_sa_plain(&base, lab_ext_plain_handler, SA_RESTART, LAB_MASK_USR1 | LAB_MASK_HUP);
    return run_chain_unguarded_test(
        cfg, &base, 2, 3, LAB_MASK_USR1 | LAB_MASK_HUP, "end of chain_unguarded_sa_handler");
}

static int test_chain_unguarded_sig_ign(const lab_cfg_t *cfg) {
    lab_register_all_ext_handlers();
    struct sigaction base;
    lab_init_sa_plain(&base, SIG_IGN, 0, 0);
    return run_chain_unguarded_test(cfg, &base, 0, 0, 0, "end of chain_unguarded_sig_ign");
}

static int test_chain_unguarded_sig_dfl(const lab_cfg_t *cfg) {
    lab_register_all_ext_handlers();

    for (unsigned int i = 0; i < LAB_TRAP_SIG_COUNT; i++) {
        int sig = lab_trap_sig_at(i);
        fflush(stdout);
        fflush(stderr);
        pid_t gpid = fork();
        if (gpid < 0) {
            return lab_failf("fork grandchild for %s failed: errno=%d",
                             lab_sig_name(sig), errno);
        }
        if (gpid == 0) {
            struct rlimit rl;
            rl.rlim_cur = 0;
            rl.rlim_max = 0;
            (void)setrlimit(RLIMIT_CORE, &rl);
            (void)alarm(5u);
            (void)lab_unblock_trap_and_alarm_sigs();

            struct sigaction dfl;
            struct sigaction dfl_inst[LAB_TRAP_SIG_COUNT];
            lab_init_sa_plain(&dfl, SIG_DFL, 0, 0);
            if (lab_install_all_trap_sigs_readback(&dfl, dfl_inst, "install sig_dfl grandchild") != 0) {
                _exit(91);
            }
            uint64_t lib = 0;
            uint64_t fn = 0;
            if (lab_open_plugin(cfg->plugin_path, &lib, &fn) != 0) {
                _exit(92);
            }

            sync_guard_ctx_t sc;
            if (lab_gate_init(&sc.entered) != 0 || lab_gate_init(&sc.proceed) != 0) {
                _exit(93);
            }
            guard_thread_arg_t ga;
            memset(&ga, 0, sizeof(ga));
            ga.fn = fn;
            ga.req.mode = LAB_MODE_BARRIER_SYNC;
            ga.req.sub_mode = LAB_MODE_RETURN;
            ga.req.arg_i32 = 1;
            ga.req.on_enter = lab_sync_on_enter;
            ga.req.wait_proceed = lab_sync_wait_proceed;
            ga.req.hook_user = &sc;

            pthread_t gtid;
            if (pthread_create(&gtid, NULL, lab_guard_thread_main, &ga) != 0) {
                _exit(94);
            }
            lab_gate_wait(&sc.entered);

            /* Main thread is unguarded; guard thread holds trap handler active. */
            (void)pthread_kill(pthread_self(), sig);

            lab_gate_signal(&sc.proceed);
            (void)pthread_join(gtid, NULL);
            _exit(99);
        }

        int st = 0;
        pid_t wrc;
        do {
            wrc = waitpid(gpid, &st, 0);
        } while (wrc < 0 && errno == EINTR);
        if (wrc != gpid) {
            return lab_failf("waitpid grandchild %s failed: errno=%d", lab_sig_name(sig), errno);
        }
        if (!WIFSIGNALED(st) || WTERMSIG(st) != sig) {
            return lab_failf("SIG_DFL %s expected signal death %d, got exited=%d code=%d sig=%d",
                             lab_sig_name(sig), sig,
                             WIFEXITED(st) ? 1 : 0,
                             WIFEXITED(st) ? WEXITSTATUS(st) : -1,
                             WIFSIGNALED(st) ? WTERMSIG(st) : -1);
        }
    }
    return 0;
}

/* ------------------------------------------------------------------------- */
/* Group (c): Worker vs main thread concurrency                              */
/* ------------------------------------------------------------------------- */

static int test_thread_worker_guarded_and_restore(const lab_cfg_t *cfg) {
    lab_register_all_ext_handlers();
    struct sigaction base;
    struct sigaction installed[LAB_TRAP_SIG_COUNT];
    lab_init_sa_siginfo(&base, lab_ext_siginfo_a, SA_ONSTACK | SA_RESTART, LAB_MASK_USR1);
    if (lab_install_all_trap_sigs_readback(
            &base, installed, "install thread_worker_guarded_and_restore") != 0) {
        return 1;
    }

    uint64_t lib = 0;
    uint64_t fn = 0;
    if (lab_open_plugin(cfg->plugin_path, &lib, &fn) != 0) {
        return 1;
    }

    guard_thread_arg_t ga;
    memset(&ga, 0, sizeof(ga));
    ga.fn = fn;
    ga.req.mode = LAB_MODE_RETURN;
    ga.req.arg_i32 = 2222;
    pthread_t tid;
    if (pthread_create(&tid, NULL, lab_guard_thread_main, &ga) != 0) {
        return lab_failf("pthread_create failed");
    }
    (void)pthread_join(tid, NULL);
    if (ga.rc != 2222 || ga.err[0] != '\0') {
        return lab_failf("worker normal failed: rc=%d err='%s'", ga.rc, ga.err);
    }

    memset(&ga, 0, sizeof(ga));
    ga.fn = fn;
    ga.req.mode = LAB_MODE_RAISE;
    ga.req.sig = SIGSEGV;
    ga.req.arg_i32 = 1;
    if (pthread_create(&tid, NULL, lab_guard_thread_main, &ga) != 0) {
        return lab_failf("pthread_create(trap) failed");
    }
    (void)pthread_join(tid, NULL);
    if (ga.rc != -100 - SIGSEGV || strstr(ga.err, "SIGSEGV") == NULL) {
        return lab_failf("worker trap failed: rc=%d err='%s'", ga.rc, ga.err);
    }

    (void)xb_hot_close(lib);
    return lab_assert_all_trap_sigs_match_exact(
        installed, "end of thread_worker_guarded_and_restore");
}

typedef struct overlap_ctx {
    lab_gate_t first_entered;
    lab_gate_t second_entered;
    lab_gate_t second_proceed;
    lab_gate_t second_done;
} overlap_ctx_t;

static void lab_ov_first_enter(void *u) {
    lab_gate_signal(&((overlap_ctx_t *)u)->first_entered);
}

static void lab_ov_first_wait(void *u) {
    overlap_ctx_t *oc = (overlap_ctx_t *)u;
    lab_gate_wait(&oc->second_entered);
    lab_gate_signal(&oc->second_proceed);
    lab_gate_wait(&oc->second_done);
}

static void lab_ov_second_enter(void *u) {
    lab_gate_signal(&((overlap_ctx_t *)u)->second_entered);
}

static void lab_ov_second_wait(void *u) {
    overlap_ctx_t *oc = (overlap_ctx_t *)u;
    lab_gate_wait(&oc->first_entered);
    lab_gate_wait(&oc->second_proceed);
}

typedef struct overlap_worker_arg {
    uint64_t fn;
    overlap_ctx_t *oc;
    int worker_is_trapper;
    int trap_sig;
    int32_t rc;
    char err[256];
} overlap_worker_arg_t;

static void *lab_overlap_worker(void *arg) {
    overlap_worker_arg_t *ow = (overlap_worker_arg_t *)arg;
    (void)lab_unblock_trap_and_alarm_sigs();

    lab_event_req_t req;
    memset(&req, 0, sizeof(req));
    req.mode = LAB_MODE_BARRIER_SYNC;
    req.hook_user = ow->oc;

    if (ow->worker_is_trapper) {
        req.on_enter = lab_ov_second_enter;
        req.wait_proceed = lab_ov_second_wait;
        req.sub_mode = LAB_MODE_RAISE;
        req.sig = ow->trap_sig;
        req.arg_i32 = 1;
        ow->rc = xb_hot_invoke_on_event(ow->fn, (uint64_t)(uintptr_t)&req);
        lab_get_last_error(ow->err, sizeof(ow->err));
        lab_gate_signal(&ow->oc->second_done);
    } else {
        req.on_enter = lab_ov_first_enter;
        req.wait_proceed = lab_ov_first_wait;
        req.sub_mode = LAB_MODE_RETURN;
        req.arg_i32 = 9002;
        ow->rc = xb_hot_invoke_on_event(ow->fn, (uint64_t)(uintptr_t)&req);
        lab_get_last_error(ow->err, sizeof(ow->err));
    }
    return NULL;
}

static int test_thread_concurrent_overlap_trap_isolation(const lab_cfg_t *cfg) {
    char err[256];
    lab_register_all_ext_handlers();
    struct sigaction base;
    struct sigaction installed[LAB_TRAP_SIG_COUNT];
    lab_init_sa_siginfo(&base, lab_ext_siginfo_a, SA_ONSTACK | SA_NODEFER, LAB_MASK_USR1);
    if (lab_install_all_trap_sigs_readback(&base, installed, "install overlap_trap_isolation") != 0) {
        return 1;
    }

    uint64_t lib = 0;
    uint64_t fn = 0;
    if (lab_open_plugin(cfg->plugin_path, &lib, &fn) != 0) {
        return 1;
    }

    /* Phase 1: worker traps on SIGBUS while main holds its guarded frame. */
    overlap_ctx_t oc;
    if (lab_gate_init(&oc.first_entered) != 0 ||
        lab_gate_init(&oc.second_entered) != 0 ||
        lab_gate_init(&oc.second_proceed) != 0 ||
        lab_gate_init(&oc.second_done) != 0) {
        return lab_failf("gate init failed");
    }

    overlap_worker_arg_t ow;
    memset(&ow, 0, sizeof(ow));
    ow.fn = fn;
    ow.oc = &oc;
    ow.worker_is_trapper = 1;
    ow.trap_sig = SIGBUS;

    pthread_t tid;
    if (pthread_create(&tid, NULL, lab_overlap_worker, &ow) != 0) {
        return lab_failf("pthread_create(phase1) failed");
    }

    lab_event_req_t mreq;
    memset(&mreq, 0, sizeof(mreq));
    mreq.mode = LAB_MODE_BARRIER_SYNC;
    mreq.on_enter = lab_ov_first_enter;
    mreq.wait_proceed = lab_ov_first_wait;
    mreq.sub_mode = LAB_MODE_RETURN;
    mreq.arg_i32 = 9001;
    mreq.hook_user = &oc;

    int32_t mrc = xb_hot_invoke_on_event(fn, (uint64_t)(uintptr_t)&mreq);
    lab_get_last_error(err, sizeof(err));
    (void)pthread_join(tid, NULL);

    lab_gate_destroy(&oc.first_entered);
    lab_gate_destroy(&oc.second_entered);
    lab_gate_destroy(&oc.second_proceed);
    lab_gate_destroy(&oc.second_done);

    if (ow.rc != -100 - SIGBUS || strstr(ow.err, "SIGBUS") == NULL) {
        return lab_failf("phase1 worker trap failed: rc=%d err='%s'", ow.rc, ow.err);
    }
    if (mrc != 9001 || err[0] != '\0') {
        return lab_failf("phase1 main polluted: rc=%d err='%s'", mrc, err);
    }

    /* Phase 2: main traps on SIGFPE while worker holds its guarded frame. */
    if (lab_gate_init(&oc.first_entered) != 0 ||
        lab_gate_init(&oc.second_entered) != 0 ||
        lab_gate_init(&oc.second_proceed) != 0 ||
        lab_gate_init(&oc.second_done) != 0) {
        return lab_failf("gate init phase2 failed");
    }

    memset(&ow, 0, sizeof(ow));
    ow.fn = fn;
    ow.oc = &oc;
    ow.worker_is_trapper = 0;

    if (pthread_create(&tid, NULL, lab_overlap_worker, &ow) != 0) {
        return lab_failf("pthread_create(phase2) failed");
    }

    memset(&mreq, 0, sizeof(mreq));
    mreq.mode = LAB_MODE_BARRIER_SYNC;
    mreq.on_enter = lab_ov_second_enter;
    mreq.wait_proceed = lab_ov_second_wait;
    mreq.sub_mode = LAB_MODE_RAISE;
    mreq.sig = SIGFPE;
    mreq.arg_i32 = 1;
    mreq.hook_user = &oc;

    mrc = xb_hot_invoke_on_event(fn, (uint64_t)(uintptr_t)&mreq);
    lab_get_last_error(err, sizeof(err));
    lab_gate_signal(&oc.second_done);
    (void)pthread_join(tid, NULL);

    lab_gate_destroy(&oc.first_entered);
    lab_gate_destroy(&oc.second_entered);
    lab_gate_destroy(&oc.second_proceed);
    lab_gate_destroy(&oc.second_done);

    if (mrc != -100 - SIGFPE || strstr(err, "SIGFPE") == NULL) {
        return lab_failf("phase2 main trap failed: rc=%d err='%s'", mrc, err);
    }
    if (ow.rc != 9002 || ow.err[0] != '\0') {
        return lab_failf("phase2 worker polluted: rc=%d err='%s'", ow.rc, ow.err);
    }

    (void)xb_hot_close(lib);
    return lab_assert_all_trap_sigs_match_exact(installed, "end of overlap_trap_isolation");
}

static int test_thread_concurrent_unguarded_chain_and_guarded_trap(const lab_cfg_t *cfg) {
    lab_register_all_ext_handlers();
    struct sigaction base;
    struct sigaction installed[LAB_TRAP_SIG_COUNT];
    lab_init_sa_siginfo(&base, lab_ext_siginfo_a, SA_ONSTACK, LAB_MASK_USR1 | LAB_MASK_USR2);
    if (lab_install_all_trap_sigs_readback(
            &base, installed, "install concurrent_chain_and_trap") != 0) {
        return 1;
    }

    uint64_t lib = 0;
    uint64_t fn = 0;
    if (lab_open_plugin(cfg->plugin_path, &lib, &fn) != 0) {
        return 1;
    }

    sync_guard_ctx_t sc;
    if (lab_gate_init(&sc.entered) != 0 || lab_gate_init(&sc.proceed) != 0) {
        return lab_failf("gate init failed");
    }

    guard_thread_arg_t holder;
    memset(&holder, 0, sizeof(holder));
    holder.fn = fn;
    holder.req.mode = LAB_MODE_BARRIER_SYNC;
    holder.req.sub_mode = LAB_MODE_RETURN;
    holder.req.arg_i32 = 4444;
    holder.req.on_enter = lab_sync_on_enter;
    holder.req.wait_proceed = lab_sync_wait_proceed;
    holder.req.hook_user = &sc;

    pthread_t thold;
    if (pthread_create(&thold, NULL, lab_guard_thread_main, &holder) != 0) {
        return lab_failf("pthread_create(holder) failed");
    }
    lab_gate_wait(&sc.entered);

    unguarded_sig_arg_t ua;
    memset(&ua, 0, sizeof(ua));
    ua.sig_list[0] = SIGTRAP;
    ua.sig_count = 1u;
    ua.expect_handler_kind = 1;
    ua.expect_which = 1;
    ua.expect_mask_bits = LAB_MASK_USR1 | LAB_MASK_USR2;

    guard_thread_arg_t trapper;
    memset(&trapper, 0, sizeof(trapper));
    trapper.fn = fn;
    trapper.req.mode = LAB_MODE_RAISE;
    trapper.req.sig = SIGSEGV;
    trapper.req.arg_i32 = 1;

    pthread_t tb, tc;
    int rc_b = pthread_create(&tb, NULL, lab_unguarded_sig_worker, &ua);
    int rc_c = (rc_b == 0) ? pthread_create(&tc, NULL, lab_guard_thread_main, &trapper) : -1;
    if (rc_b != 0 || rc_c != 0) {
        if (rc_b == 0) {
            (void)pthread_join(tb, NULL);
        }
        lab_gate_signal(&sc.proceed);
        (void)pthread_join(thold, NULL);
        lab_gate_destroy(&sc.entered);
        lab_gate_destroy(&sc.proceed);
        return lab_failf("pthread_create(chain/trap) failed");
    }
    (void)pthread_join(tb, NULL);
    (void)pthread_join(tc, NULL);
    lab_gate_signal(&sc.proceed);
    (void)pthread_join(thold, NULL);

    lab_gate_destroy(&sc.entered);
    lab_gate_destroy(&sc.proceed);

    if (ua.fail) {
        return lab_failf("unguarded chain worker failed: %s", ua.msg);
    }
    if (trapper.rc != -100 - SIGSEGV || strstr(trapper.err, "SIGSEGV") == NULL) {
        return lab_failf("concurrent trapper failed: rc=%d err='%s'", trapper.rc, trapper.err);
    }
    if (holder.rc != 4444 || holder.err[0] != '\0') {
        return lab_failf("holder thread failed: rc=%d err='%s'", holder.rc, holder.err);
    }
    (void)xb_hot_close(lib);
    return lab_assert_all_trap_sigs_match_exact(installed, "end of concurrent_chain_and_trap");
}

typedef struct stress_worker_arg {
    uint64_t fn;
    lab_latch_t *start;
    unsigned int id;
    int fail;
    char msg[256];
} stress_worker_arg_t;

static void *lab_stress_worker(void *arg) {
    stress_worker_arg_t *sw = (stress_worker_arg_t *)arg;
    (void)lab_unblock_trap_and_alarm_sigs();
    char err[256];

    lab_latch_arrive_and_wait(sw->start);

    for (unsigned int i = 0; i < LAB_STRESS_NORM_ITERS; i++) {
        lab_event_req_t req;
        memset(&req, 0, sizeof(req));
        req.mode = LAB_MODE_RETURN;
        req.arg_i32 = (int32_t)(10000u + sw->id * 100u + i);
        int32_t rc = xb_hot_invoke_on_event(sw->fn, (uint64_t)(uintptr_t)&req);
        if (rc != req.arg_i32 || !req.completed) {
            sw->fail = 1;
            snprintf(sw->msg, sizeof(sw->msg), "w%u norm %u rc=%d", sw->id, i, rc);
            return NULL;
        }
        if ((i % 5u) == 0u && i < (LAB_STRESS_TRAP_ITERS * 5u)) {
            memset(&req, 0, sizeof(req));
            req.mode = LAB_MODE_RAISE;
            req.sig = SIGTRAP;
            req.arg_i32 = 1;
            rc = xb_hot_invoke_on_event(sw->fn, (uint64_t)(uintptr_t)&req);
            lab_get_last_error(err, sizeof(err));
            if (rc != -100 - SIGTRAP || strstr(err, "SIGTRAP") == NULL) {
                sw->fail = 1;
                snprintf(sw->msg, sizeof(sw->msg), "w%u trap %u rc=%d err='%s'",
                         sw->id, i, rc, err);
                return NULL;
            }
        }
    }
    return NULL;
}

static int test_thread_concurrent_refcount_stress(const lab_cfg_t *cfg) {
    lab_register_all_ext_handlers();
    struct sigaction base;
    struct sigaction installed[LAB_TRAP_SIG_COUNT];
    lab_init_sa_siginfo(&base, lab_ext_siginfo_a, SA_ONSTACK | SA_NODEFER, LAB_MASK_USR1);
    if (lab_install_all_trap_sigs_readback(
            &base, installed, "install concurrent_refcount_stress") != 0) {
        return 1;
    }

    uint64_t lib = 0;
    uint64_t fn = 0;
    if (lab_open_plugin(cfg->plugin_path, &lib, &fn) != 0) {
        return 1;
    }

    lab_latch_t start;
    if (lab_latch_init(&start, (int)LAB_STRESS_WORKERS) != 0) {
        return lab_failf("latch init failed");
    }

    pthread_t tids[LAB_STRESS_WORKERS];
    stress_worker_arg_t args[LAB_STRESS_WORKERS];
    memset(args, 0, sizeof(args));

    for (unsigned int i = 0; i < LAB_STRESS_WORKERS; i++) {
        args[i].fn = fn;
        args[i].start = &start;
        args[i].id = i;
        if (pthread_create(&tids[i], NULL, lab_stress_worker, &args[i]) != 0) {
            return lab_failf("pthread_create(stress %u) failed", i);
        }
    }
    for (unsigned int i = 0; i < LAB_STRESS_WORKERS; i++) {
        (void)pthread_join(tids[i], NULL);
    }
    lab_latch_destroy(&start);

    for (unsigned int i = 0; i < LAB_STRESS_WORKERS; i++) {
        if (args[i].fail) {
            return lab_failf("stress failed: %s", args[i].msg);
        }
    }
    (void)xb_hot_close(lib);
    return lab_assert_all_trap_sigs_match_exact(installed, "end of concurrent_refcount_stress");
}

/* ------------------------------------------------------------------------- */
/* Group (d): Restore after external handler changes                         */
/* ------------------------------------------------------------------------- */

static int check_restore_case(
    const lab_cfg_t *cfg,
    const struct sigaction *base,
    const char *label
) {
    struct sigaction installed[LAB_TRAP_SIG_COUNT];
    if (lab_install_all_trap_sigs_readback(base, installed, label) != 0) {
        return 1;
    }
    uint64_t lib = 0;
    uint64_t fn = 0;
    if (lab_open_plugin(cfg->plugin_path, &lib, &fn) != 0) {
        return 1;
    }
    lab_event_req_t req;
    memset(&req, 0, sizeof(req));
    req.mode = LAB_MODE_RETURN;
    req.arg_i32 = 77;
    if (xb_hot_invoke_on_event(fn, (uint64_t)(uintptr_t)&req) != 77) {
        (void)xb_hot_close(lib);
        return lab_failf("%s: normal call failed", label);
    }
    memset(&req, 0, sizeof(req));
    req.mode = LAB_MODE_RAISE;
    req.sig = SIGSEGV;
    req.arg_i32 = 1;
    if (xb_hot_invoke_on_event(fn, (uint64_t)(uintptr_t)&req) != -100 - SIGSEGV) {
        (void)xb_hot_close(lib);
        return lab_failf("%s: trap call failed", label);
    }
    if (xb_hot_close(lib) != 0) {
        return lab_failf("%s: xb_hot_close failed", label);
    }
    return lab_assert_all_trap_sigs_match_exact(installed, label);
}

static int test_restore_baseline_rich_flags_and_masks(const lab_cfg_t *cfg) {
    lab_register_all_ext_handlers();

    struct sigaction sa;
    lab_init_sa_siginfo(&sa, lab_ext_siginfo_a,
                        SA_ONSTACK | SA_NODEFER | SA_RESTART,
                        LAB_MASK_HUP | LAB_MASK_USR1 | LAB_MASK_USR2);
    if (check_restore_case(cfg, &sa, "restore_siginfo_rich") != 0) {
        return 1;
    }

    lab_init_sa_plain(&sa, lab_ext_plain_handler, SA_ONSTACK | SA_RESTART,
                      LAB_MASK_USR2 | LAB_MASK_PIPE);
    if (check_restore_case(cfg, &sa, "restore_plain_rich") != 0) {
        return 1;
    }

    lab_init_sa_siginfo(&sa, lab_ext_siginfo_b, SA_RESETHAND, LAB_MASK_USR1);
    if (check_restore_case(cfg, &sa, "restore_siginfo_resethand") != 0) {
        return 1;
    }

    lab_init_sa_plain(&sa, SIG_IGN, 0, 0);
    if (check_restore_case(cfg, &sa, "restore_sig_ign") != 0) {
        return 1;
    }

    lab_init_sa_plain(&sa, SIG_DFL, 0, 0);
    if (check_restore_case(cfg, &sa, "restore_sig_dfl") != 0) {
        return 1;
    }
    return 0;
}

static int verify_single_sig_chain(
    uint64_t fn,
    int sig,
    int expect_which,
    int expect_mask_bits,
    const char *label
) {
    sync_guard_ctx_t sc;
    if (lab_gate_init(&sc.entered) != 0 || lab_gate_init(&sc.proceed) != 0) {
        return lab_failf("%s: gate init failed", label);
    }

    guard_thread_arg_t ga;
    memset(&ga, 0, sizeof(ga));
    ga.fn = fn;
    ga.req.mode = LAB_MODE_BARRIER_SYNC;
    ga.req.sub_mode = LAB_MODE_RETURN;
    ga.req.arg_i32 = 3030;
    ga.req.on_enter = lab_sync_on_enter;
    ga.req.wait_proceed = lab_sync_wait_proceed;
    ga.req.hook_user = &sc;

    pthread_t gtid;
    if (pthread_create(&gtid, NULL, lab_guard_thread_main, &ga) != 0) {
        return lab_failf("%s: pthread_create(guard) failed", label);
    }
    lab_gate_wait(&sc.entered);

    unguarded_sig_arg_t ua;
    memset(&ua, 0, sizeof(ua));
    ua.sig_list[0] = sig;
    ua.sig_count = 1u;
    ua.expect_handler_kind = 1;
    ua.expect_which = expect_which;
    ua.expect_mask_bits = expect_mask_bits;

    pthread_t wtid;
    if (pthread_create(&wtid, NULL, lab_unguarded_sig_worker, &ua) != 0) {
        lab_gate_signal(&sc.proceed);
        (void)pthread_join(gtid, NULL);
        return lab_failf("%s: pthread_create(worker) failed", label);
    }
    (void)pthread_join(wtid, NULL);
    lab_gate_signal(&sc.proceed);
    (void)pthread_join(gtid, NULL);

    lab_gate_destroy(&sc.entered);
    lab_gate_destroy(&sc.proceed);

    if (ua.fail) {
        return lab_failf("%s: %s", label, ua.msg);
    }
    if (ga.rc != 3030 || ga.err[0] != '\0') {
        return lab_failf("%s: guard failed rc=%d err='%s'", label, ga.rc, ga.err);
    }
    return 0;
}

static int test_external_change_between_calls_new_handler(const lab_cfg_t *cfg) {
    lab_register_all_ext_handlers();
    uint64_t lib = 0;
    uint64_t fn = 0;
    if (lab_open_plugin(cfg->plugin_path, &lib, &fn) != 0) {
        return 1;
    }

    struct sigaction ext_a, ext_b;
    struct sigaction ext_a_inst[LAB_TRAP_SIG_COUNT];
    struct sigaction ext_b_inst[LAB_TRAP_SIG_COUNT];
    lab_init_sa_siginfo(&ext_a, lab_ext_siginfo_a, SA_ONSTACK, LAB_MASK_USR1);
    lab_init_sa_siginfo(&ext_b, lab_ext_siginfo_b, SA_NODEFER, LAB_MASK_USR2);

    if (lab_install_all_trap_sigs_readback(&ext_a, ext_a_inst, "install ext_a") != 0) {
        return 1;
    }
    lab_event_req_t req;
    memset(&req, 0, sizeof(req));
    req.mode = LAB_MODE_RETURN;
    req.arg_i32 = 11;
    if (xb_hot_invoke_on_event(fn, (uint64_t)(uintptr_t)&req) != 11) {
        return lab_failf("initial call failed");
    }

    /* External change while lib stays open: next guarded call must detect,
     * chain to, stabilize on, and restore ext_b when lib closes. */
    if (lab_install_all_trap_sigs_readback(&ext_b, ext_b_inst, "install ext_b") != 0) {
        return 1;
    }
    if (verify_single_sig_chain(fn, SIGTRAP, 2, LAB_MASK_USR2, "chain_ext_b") != 0) {
        return 1;
    }

    lab_sa_stats_t s0, s1, d;
    lab_sa_stats_capture(&s0);
    if (xb_hot_invoke_on_event(fn, (uint64_t)(uintptr_t)&req) != 11) {
        return lab_failf("post-ext_b steady call failed");
    }
    lab_sa_stats_capture(&s1);
    lab_sa_stats_diff(&s1, &s0, &d);
    if (d.total != (uint64_t)LAB_TRAP_SIG_COUNT || d.query != (uint64_t)LAB_TRAP_SIG_COUNT ||
        d.mutate != 0u) {
        return lab_failf("post-ext_b steady call expected %u query-only/0 mutate, got total=%llu query=%llu mutate=%llu",
                         LAB_TRAP_SIG_COUNT,
                         (unsigned long long)d.total,
                         (unsigned long long)d.query,
                         (unsigned long long)d.mutate);
    }

    if (xb_hot_close(lib) != 0) {
        return lab_failf("xb_hot_close failed");
    }
    return lab_assert_all_trap_sigs_match_exact(
        ext_b_inst, "after close following external change to ext_b");
}

static int test_external_change_between_calls_same_ptr_new_flags_mask(const lab_cfg_t *cfg) {
    lab_register_all_ext_handlers();
    uint64_t lib = 0;
    uint64_t fn = 0;
    if (lab_open_plugin(cfg->plugin_path, &lib, &fn) != 0) {
        return 1;
    }

    struct sigaction v1, v2;
    struct sigaction v1_inst[LAB_TRAP_SIG_COUNT];
    struct sigaction v2_inst[LAB_TRAP_SIG_COUNT];
    lab_init_sa_siginfo(&v1, lab_ext_siginfo_a, SA_ONSTACK, LAB_MASK_USR1);
    lab_init_sa_siginfo(&v2, lab_ext_siginfo_a, SA_NODEFER | SA_RESTART,
                        LAB_MASK_USR2 | LAB_MASK_PIPE);

    if (lab_install_all_trap_sigs_readback(&v1, v1_inst, "install v1") != 0) {
        return 1;
    }
    lab_event_req_t req;
    memset(&req, 0, sizeof(req));
    req.mode = LAB_MODE_RETURN;
    req.arg_i32 = 22;
    if (xb_hot_invoke_on_event(fn, (uint64_t)(uintptr_t)&req) != 22) {
        return lab_failf("v1 call failed");
    }

    /* Same handler pointer, updated flags & mask while lib remains open. */
    if (lab_install_all_trap_sigs_readback(&v2, v2_inst, "install v2") != 0) {
        return 1;
    }
    if (verify_single_sig_chain(fn, SIGTRAP, 1, LAB_MASK_USR2 | LAB_MASK_PIPE, "chain_v2") != 0) {
        return 1;
    }
    if ((g_ext_obs_mask_bits & LAB_MASK_USR1) != 0) {
        return lab_failf("stale LAB_MASK_USR1 was still blocked in chained v2 handler (0x%x)",
                         (int)g_ext_obs_mask_bits);
    }
    if (xb_hot_close(lib) != 0) {
        return lab_failf("xb_hot_close failed");
    }
    return lab_assert_all_trap_sigs_match_exact(
        v2_inst, "after close following same-ptr flags+mask update to v2");
}

static int test_external_change_during_call_by_plugin(const lab_cfg_t *cfg) {
    lab_register_all_ext_handlers();

    struct sigaction ext_a, ext_b, ext_a_v2;
    struct sigaction ext_a_inst[LAB_TRAP_SIG_COUNT];
    struct sigaction ext_b_inst;
    struct sigaction ext_a_v2_inst;
    lab_init_sa_siginfo(&ext_a, lab_ext_siginfo_a, SA_ONSTACK, LAB_MASK_USR1);
    lab_init_sa_siginfo(&ext_b, lab_ext_siginfo_b, SA_NODEFER, LAB_MASK_USR2);
    lab_init_sa_siginfo(&ext_a_v2, lab_ext_siginfo_a, SA_RESTART,
                        LAB_MASK_USR2 | LAB_MASK_PIPE);

    /* Sub-case A: plugin installs a different handler pointer on SIGSEGV. */
    if (lab_install_all_trap_sigs_readback(&ext_a, ext_a_inst, "install plugin sub-case A") != 0) {
        return 1;
    }
    uint64_t lib = 0;
    uint64_t fn = 0;
    if (lab_open_plugin(cfg->plugin_path, &lib, &fn) != 0) {
        return 1;
    }
    lab_event_req_t req;
    memset(&req, 0, sizeof(req));
    req.mode = LAB_MODE_INSTALL_SIGACTION;
    req.sig = SIGSEGV;
    req.new_sa = ext_b;
    req.arg_i32 = 515;
    int32_t rc = xb_hot_invoke_on_event(fn, (uint64_t)(uintptr_t)&req);
    if (rc != 515 || req.observed_rc != 0) {
        return lab_failf("plugin install SIGSEGV failed: rc=%d obs_rc=%d errno=%d",
                         rc, (int)req.observed_rc, (int)req.observed_errno);
    }
    /* Must NOT be clobbered immediately after guarded call returns. */
    if (lab_readback_sig_verify(
            SIGSEGV, &ext_b, &ext_b_inst, "immediate after plugin changed SIGSEGV") != 0) {
        return 1;
    }

    /* Subsequent guarded call must chain SIGSEGV to ext_b, and close must restore ext_b. */
    if (verify_single_sig_chain(fn, SIGSEGV, 2, LAB_MASK_USR2, "subsequent_chain_ext_b") != 0) {
        return 1;
    }
    if (xb_hot_close(lib) != 0) {
        return lab_failf("xb_hot_close(sub-case A) failed");
    }
    for (unsigned int i = 0; i < LAB_TRAP_SIG_COUNT; i++) {
        int sig = lab_trap_sig_at(i);
        const struct sigaction *exp = (sig == SIGSEGV) ? &ext_b_inst : &ext_a_inst[i];
        if (lab_assert_sig_matches_exact(sig, exp, "after close in plugin sub-case A") != 0) {
            return 1;
        }
    }

    /* Sub-case B: plugin keeps same handler pointer on SIGBUS, changes flags+mask. */
    if (lab_install_all_trap_sigs_readback(&ext_a, ext_a_inst, "install plugin sub-case B") != 0) {
        return 1;
    }
    if (lab_open_plugin(cfg->plugin_path, &lib, &fn) != 0) {
        return 1;
    }
    memset(&req, 0, sizeof(req));
    req.mode = LAB_MODE_INSTALL_SIGACTION;
    req.sig = SIGBUS;
    req.new_sa = ext_a_v2;
    req.arg_i32 = 516;
    rc = xb_hot_invoke_on_event(fn, (uint64_t)(uintptr_t)&req);
    if (rc != 516 || req.observed_rc != 0) {
        return lab_failf("plugin install SIGBUS failed: rc=%d obs_rc=%d", rc, (int)req.observed_rc);
    }
    if (lab_readback_sig_verify(
            SIGBUS, &ext_a_v2, &ext_a_v2_inst, "immediate after plugin changed SIGBUS") != 0) {
        return 1;
    }
    if (xb_hot_close(lib) != 0) {
        return lab_failf("xb_hot_close(sub-case B) failed");
    }
    for (unsigned int i = 0; i < LAB_TRAP_SIG_COUNT; i++) {
        int sig = lab_trap_sig_at(i);
        const struct sigaction *exp = (sig == SIGBUS) ? &ext_a_v2_inst : &ext_a_inst[i];
        if (lab_assert_sig_matches_exact(sig, exp, "after close in plugin sub-case B") != 0) {
            return 1;
        }
    }
    return 0;
}

static int test_external_change_during_call_by_other_thread(const lab_cfg_t *cfg) {
    lab_register_all_ext_handlers();

    struct sigaction ext_a, ext_b;
    struct sigaction ext_a_inst[LAB_TRAP_SIG_COUNT];
    struct sigaction ext_b_inst;
    lab_init_sa_siginfo(&ext_a, lab_ext_siginfo_a, SA_ONSTACK, LAB_MASK_USR1);
    lab_init_sa_siginfo(&ext_b, lab_ext_siginfo_b, SA_NODEFER | SA_RESTART, LAB_MASK_USR2);
    if (lab_install_all_trap_sigs_readback(
            &ext_a, ext_a_inst, "install external_change_during_call_by_other_thread") != 0) {
        return 1;
    }

    uint64_t lib = 0;
    uint64_t fn = 0;
    if (lab_open_plugin(cfg->plugin_path, &lib, &fn) != 0) {
        return 1;
    }

    sync_guard_ctx_t sc;
    if (lab_gate_init(&sc.entered) != 0 || lab_gate_init(&sc.proceed) != 0) {
        return lab_failf("gate init failed");
    }

    guard_thread_arg_t ga;
    memset(&ga, 0, sizeof(ga));
    ga.fn = fn;
    ga.req.mode = LAB_MODE_BARRIER_SYNC;
    ga.req.sub_mode = LAB_MODE_RETURN;
    ga.req.arg_i32 = 6001;
    ga.req.on_enter = lab_sync_on_enter;
    ga.req.wait_proceed = lab_sync_wait_proceed;
    ga.req.hook_user = &sc;

    pthread_t gtid;
    if (pthread_create(&gtid, NULL, lab_guard_thread_main, &ga) != 0) {
        return lab_failf("pthread_create(guard) failed");
    }
    lab_gate_wait(&sc.entered);

    if (lab_install_and_readback_sig(
            SIGTRAP, &ext_b, &ext_b_inst, "external thread install SIGTRAP") != 0) {
        lab_gate_signal(&sc.proceed);
        (void)pthread_join(gtid, NULL);
        lab_gate_destroy(&sc.entered);
        lab_gate_destroy(&sc.proceed);
        return 1;
    }

    lab_gate_signal(&sc.proceed);
    (void)pthread_join(gtid, NULL);
    lab_gate_destroy(&sc.entered);
    lab_gate_destroy(&sc.proceed);

    if (ga.rc != 6001 || ga.err[0] != '\0') {
        return lab_failf("guard thread failed: rc=%d err='%s'", ga.rc, ga.err);
    }
    /* Must NOT be clobbered immediately after guarded call returns. */
    if (lab_assert_sig_matches_exact(
            SIGTRAP, &ext_b_inst, "immediate after concurrent external change") != 0) {
        return 1;
    }

    /* Must still NOT be clobbered after closing the library. */
    if (xb_hot_close(lib) != 0) {
        return lab_failf("xb_hot_close failed");
    }
    for (unsigned int i = 0; i < LAB_TRAP_SIG_COUNT; i++) {
        int sig = lab_trap_sig_at(i);
        const struct sigaction *exp = (sig == SIGTRAP) ? &ext_b_inst : &ext_a_inst[i];
        if (lab_assert_sig_matches_exact(
                sig, exp, "after close following concurrent external change") != 0) {
            return 1;
        }
    }

    /* Re-open and confirm subsequent guarded call chains SIGTRAP to ext_b. */
    if (lab_open_plugin(cfg->plugin_path, &lib, &fn) != 0) {
        return 1;
    }
    if (verify_single_sig_chain(fn, SIGTRAP, 2, LAB_MASK_USR2, "post_ext_thread_chain") != 0) {
        return 1;
    }
    if (xb_hot_close(lib) != 0) {
        return lab_failf("xb_hot_close(reopen) failed");
    }
    return lab_assert_sig_matches_exact(
        SIGTRAP, &ext_b_inst, "after post_ext_thread_chain close");
}

static int test_external_change_self_fn_flags_not_blunted(const lab_cfg_t *cfg) {
    lab_register_all_ext_handlers();
    struct sigaction ext_a;
    struct sigaction ext_a_inst[LAB_TRAP_SIG_COUNT];
    lab_init_sa_siginfo(&ext_a, lab_ext_siginfo_a, SA_ONSTACK, LAB_MASK_USR1);
    if (lab_install_all_trap_sigs_readback(
            &ext_a, ext_a_inst, "install external_change_self_fn_flags_not_blunted") != 0) {
        return 1;
    }

    uint64_t lib = 0;
    uint64_t fn = 0;
    if (lab_open_plugin(cfg->plugin_path, &lib, &fn) != 0) {
        return 1;
    }

    lab_event_req_t req;
    memset(&req, 0, sizeof(req));
    req.mode = LAB_MODE_RETURN;
    req.arg_i32 = 31;
    if (xb_hot_invoke_on_event(fn, (uint64_t)(uintptr_t)&req) != 31) {
        return lab_failf("initial call failed");
    }

    struct sigaction cur;
    memset(&cur, 0, sizeof(cur));
    if (lab_raw_sigaction(SIGTRAP, NULL, &cur) != 0) {
        return lab_failf("query SIGTRAP failed: errno=%d", errno);
    }
    if ((cur.sa_flags & SA_SIGINFO) == 0 || cur.sa_sigaction == ext_a.sa_sigaction) {
        return lab_failf("expected trap handler to be pinned on SIGTRAP");
    }

    /* Externally re-register the same trap handler pointer with new flags+mask. */
    struct sigaction edited = cur;
    struct sigaction edited_inst;
    edited.sa_flags |= SA_NODEFER;
    sigaddset(&edited.sa_mask, SIGUSR2);
    if (lab_install_and_readback_sig(
            SIGTRAP, &edited, &edited_inst, "re-register edited SIGTRAP") != 0) {
        return 1;
    }

    if (xb_hot_invoke_on_event(fn, (uint64_t)(uintptr_t)&req) != 31) {
        return lab_failf("second call after self-fn edit failed");
    }
    if (lab_assert_sig_matches_exact(
            SIGTRAP, &edited_inst, "immediate after second call post self-fn edit") != 0) {
        return 1;
    }
    if (xb_hot_close(lib) != 0) {
        return lab_failf("xb_hot_close failed");
    }
    for (unsigned int i = 0; i < LAB_TRAP_SIG_COUNT; i++) {
        int sig = lab_trap_sig_at(i);
        const struct sigaction *exp = (sig == SIGTRAP) ? &edited_inst : &ext_a_inst[i];
        if (lab_assert_sig_matches_exact(sig, exp, "after close post self-fn edit") != 0) {
            return 1;
        }
    }
    return 0;
}

static int test_thread_close_while_in_flight_defers_restore(const lab_cfg_t *cfg) {
    char err[256];
    lab_register_all_ext_handlers();

    struct sigaction base;
    struct sigaction installed[LAB_TRAP_SIG_COUNT];
    lab_init_sa_siginfo(&base, lab_ext_siginfo_a, SA_ONSTACK | SA_NODEFER, LAB_MASK_USR1);
    if (lab_install_all_trap_sigs_readback(
            &base, installed, "install thread_close_while_in_flight_defers_restore") != 0) {
        return 1;
    }

    uint64_t lib = 0;
    uint64_t fn = 0;
    if (lab_open_plugin(cfg->plugin_path, &lib, &fn) != 0) {
        return 1;
    }

    sync_guard_ctx_t sc;
    if (lab_gate_init(&sc.entered) != 0 || lab_gate_init(&sc.proceed) != 0) {
        return lab_failf("gate init failed");
    }

    guard_thread_arg_t ga;
    memset(&ga, 0, sizeof(ga));
    ga.fn = fn;
    ga.req.mode = LAB_MODE_BARRIER_SYNC;
    ga.req.sub_mode = LAB_MODE_RAISE;
    ga.req.sig = SIGSEGV;
    ga.req.arg_i32 = 1;
    ga.req.on_enter = lab_sync_on_enter;
    ga.req.wait_proceed = lab_sync_wait_proceed;
    ga.req.hook_user = &sc;

    pthread_t wtid;
    if (pthread_create(&wtid, NULL, lab_guard_thread_main, &ga) != 0) {
        return lab_failf("pthread_create(in-flight worker) failed");
    }
    lab_gate_wait(&sc.entered);

    /* Close while worker holds an in-flight guarded call: must mark closing
     * without unpinning/restoring until the worker exits xb_lib_release(). */
    if (xb_hot_close(lib) != 0) {
        lab_get_last_error(err, sizeof(err));
        lab_gate_signal(&sc.proceed);
        (void)pthread_join(wtid, NULL);
        return lab_failf("xb_hot_close while in flight failed: %s", err);
    }
    if (lab_assert_trap_pinned_all(&base, 1, "after close while in flight") != 0) {
        lab_gate_signal(&sc.proceed);
        (void)pthread_join(wtid, NULL);
        return 1;
    }

    lab_gate_signal(&sc.proceed);
    (void)pthread_join(wtid, NULL);
    lab_gate_destroy(&sc.entered);
    lab_gate_destroy(&sc.proceed);

    if (ga.rc != -100 - SIGSEGV || strstr(ga.err, "SIGSEGV") == NULL) {
        return lab_failf("in-flight worker trap failed: rc=%d err='%s'", ga.rc, ga.err);
    }
    if (lab_assert_all_trap_sigs_match_exact(
            installed, "after in-flight worker exited post-close") != 0) {
        return 1;
    }
    lab_event_req_t req;
    memset(&req, 0, sizeof(req));
    req.mode = LAB_MODE_RETURN;
    req.arg_i32 = 1;
    if (xb_hot_invoke_on_event(fn, (uint64_t)(uintptr_t)&req) != -1 ||
        xb_hot_close(lib) != -1) {
        return lab_failf("retired handle remained usable after deferred release");
    }
    return 0;
}

/* ------------------------------------------------------------------------- */
/* Test registry & isolated fork() runner with hard timeouts                 */
/* ------------------------------------------------------------------------- */

static const lab_test_case_t g_tests[] = {
    { "lifecycle_full",                                        test_lifecycle_full },
    { "lifecycle_abi_probe_fallback",                          test_lifecycle_abi_probe_fallback },
    { "lifecycle_unguarded_only_zero_sigaction",               test_lifecycle_unguarded_only_zero_sigaction },
    { "lifecycle_two_libs_pin_and_restore",                    test_lifecycle_two_libs_pin_and_restore },
    { "churn_dfl_200",                                         test_churn_dfl_200 },
    { "churn_sa_handler_200",                                  test_churn_sa_handler_200 },
    { "churn_sa_siginfo_200",                                  test_churn_sa_siginfo_200 },
    { "churn_nested_inner_200",                                test_churn_nested_inner_200 },
    { "churn_unguarded_200",                                   test_churn_unguarded_200 },
    { "sa_restorer_invariance",                                test_sa_restorer_invariance },
    { "trap_all_5_raise_and_recover",                          test_trap_all_5_raise_and_recover },
    { "trap_nested_inner_and_outer",                           test_trap_nested_inner_and_outer },
    { "trap_max_depth_16_and_overflow",                        test_trap_max_depth_16_and_overflow },
    { "chain_unguarded_siginfo",                               test_chain_unguarded_siginfo },
    { "chain_unguarded_sa_handler",                            test_chain_unguarded_sa_handler },
    { "chain_unguarded_sig_ign",                               test_chain_unguarded_sig_ign },
    { "chain_unguarded_sig_dfl",                               test_chain_unguarded_sig_dfl },
    { "thread_worker_guarded_and_restore",                     test_thread_worker_guarded_and_restore },
    { "thread_concurrent_overlap_trap_isolation",              test_thread_concurrent_overlap_trap_isolation },
    { "thread_concurrent_unguarded_chain_and_guarded_trap",    test_thread_concurrent_unguarded_chain_and_guarded_trap },
    { "thread_concurrent_refcount_stress",                     test_thread_concurrent_refcount_stress },
    { "thread_close_while_in_flight_defers_restore",           test_thread_close_while_in_flight_defers_restore },
    { "restore_baseline_rich_flags_and_masks",                 test_restore_baseline_rich_flags_and_masks },
    { "external_change_between_calls_new_handler",             test_external_change_between_calls_new_handler },
    { "external_change_between_calls_same_ptr_new_flags_mask", test_external_change_between_calls_same_ptr_new_flags_mask },
    { "external_change_during_call_by_plugin",                 test_external_change_during_call_by_plugin },
    { "external_change_during_call_by_other_thread",           test_external_change_during_call_by_other_thread },
    { "external_change_self_fn_flags_not_blunted",             test_external_change_self_fn_flags_not_blunted },
};

static volatile sig_atomic_t g_parent_alarm_fired = 0;

static void lab_parent_alarm_handler(int sig) {
    (void)sig;
    g_parent_alarm_fired = 1;
}

static int lab_run_one_isolated(const lab_test_case_t *tc, const lab_cfg_t *cfg) {
    fflush(stdout);
    fflush(stderr);

    pid_t pid = fork();
    if (pid < 0) {
        fprintf(stderr, "[FAIL] %s: fork failed: errno=%d\n", tc->name, errno);
        return 1;
    }
    if (pid == 0) {
        g_current_test_name = tc->name;
        (void)lab_unblock_trap_and_alarm_sigs();
        (void)alarm(LAB_TEST_TIMEOUT_SEC);
        int rc = tc->fn(cfg);
        (void)alarm(0u);
        fflush(stdout);
        fflush(stderr);
        _exit((rc == 0) ? 0 : 1);
    }

    struct sigaction alrm_sa;
    struct sigaction old_alrm;
    memset(&alrm_sa, 0, sizeof(alrm_sa));
    memset(&old_alrm, 0, sizeof(old_alrm));
    alrm_sa.sa_handler = lab_parent_alarm_handler;
    sigemptyset(&alrm_sa.sa_mask);
    alrm_sa.sa_flags = 0; /* intentionally omit SA_RESTART */

    g_parent_alarm_fired = 0;
    (void)lab_raw_sigaction(SIGALRM, &alrm_sa, &old_alrm);
    (void)alarm(LAB_TEST_TIMEOUT_SEC + LAB_PARENT_GRACE_SEC);

    int status = 0;
    pid_t wrc;
    int wait_err = 0;
    do {
        wrc = waitpid(pid, &status, 0);
        wait_err = errno;
    } while (wrc < 0 && wait_err == EINTR && !g_parent_alarm_fired);
    (void)alarm(0u);
    (void)lab_raw_sigaction(SIGALRM, &old_alrm, NULL);

    if (wrc < 0 && wait_err == EINTR && g_parent_alarm_fired) {
        (void)kill(pid, SIGKILL);
        do {
            wrc = waitpid(pid, &status, 0);
        } while (wrc < 0 && errno == EINTR);
        fprintf(stderr, "[FAIL] %s: timed out (parent watchdog killed child)\n", tc->name);
        return 1;
    }
    if (wrc != pid) {
        fprintf(stderr, "[FAIL] %s: waitpid failed: errno=%d\n", tc->name, wait_err);
        return 1;
    }
    if (WIFEXITED(status) && WEXITSTATUS(status) == 0) {
        printf("[PASS] %s\n", tc->name);
        fflush(stdout);
        return 0;
    }
    if (WIFSIGNALED(status)) {
        fprintf(stderr, "[FAIL] %s: child killed by signal %d%s\n",
                tc->name, WTERMSIG(status),
                (WTERMSIG(status) == SIGALRM) ? " (timeout)" : "");
        return 1;
    }
    fprintf(stderr, "[FAIL] %s: child exited with status %d\n",
            tc->name, WIFEXITED(status) ? WEXITSTATUS(status) : -1);
    return 1;
}

int main(int argc, char **argv) {
    lab_cfg_t cfg;
    memset(&cfg, 0, sizeof(cfg));
    const char *filter = NULL;
    int list_only = 0;

    for (int i = 1; i < argc; i++) {
        if (strcmp(argv[i], "--plugin") == 0 && i + 1 < argc) {
            cfg.plugin_path = argv[++i];
        } else if (strcmp(argv[i], "--probe-plugin") == 0 && i + 1 < argc) {
            cfg.probe_plugin_path = argv[++i];
        } else if (strcmp(argv[i], "--filter") == 0 && i + 1 < argc) {
            filter = argv[++i];
        } else if (strcmp(argv[i], "--list") == 0) {
            list_only = 1;
        } else {
            fprintf(stderr,
                    "usage: %s --plugin <path> --probe-plugin <path> [--filter <sub>] [--list]\n",
                    argv[0]);
            return 2;
        }
    }

    size_t count = sizeof(g_tests) / sizeof(g_tests[0]);
    if (list_only) {
        for (size_t i = 0; i < count; i++) {
            printf("%s\n", g_tests[i].name);
        }
        return 0;
    }

    if (!cfg.plugin_path || !cfg.probe_plugin_path) {
        fprintf(stderr, "error: --plugin and --probe-plugin are required\n");
        return 2;
    }

    unsigned int ran = 0;
    unsigned int passed = 0;
    unsigned int failed = 0;
    for (size_t i = 0; i < count; i++) {
        if (filter && strstr(g_tests[i].name, filter) == NULL) {
            continue;
        }
        ran++;
        if (lab_run_one_isolated(&g_tests[i], &cfg) == 0) {
            passed++;
        } else {
            failed++;
        }
    }

    if (ran == 0u) {
        fprintf(stderr, "error: filter '%s' matched no tests\n", filter ? filter : "");
        return 2;
    }
    printf("[SUMMARY] ran=%u passed=%u failed=%u\n", ran, passed, failed);
    fflush(stdout);
    return (failed == 0u) ? 0 : 1;
}
