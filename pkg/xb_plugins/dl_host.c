#ifdef _WIN32
#include "dl_win32.h"
#else
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <netinet/in.h>
#include <poll.h>
#include <pthread.h>
#include <setjmp.h>
#include <signal.h>
#include <stdatomic.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/time.h>
#include <time.h>
#include <unistd.h>
#endif

typedef uint32_t (*xb_hot_abi_fn)(void);
typedef int32_t (*xb_hot_on_event_fn)(uint64_t ctx_handle);

/* Handle layout:
 * - Pack HTTP server handle: bit 62 = 1, bit 63 = 0, bits 61..48 = 0,
 *   bits 47..32 = bound port, bits 31..8 = non-zero 24-bit generation,
 *   bits 7..0 = 1-based slot id (1..XB_PACK_HTTP_MAX_SLOTS).
 * - Dynamic library handle: bit 61 = 1, bit 63 = 0, bit 62 = 0, bit 60 = 0,
 *   bits 59..16 = non-zero 44-bit generation, bits 15..0 = 1-based slot id.
 * - Resolved callable handle (on_event): bit 60 = 1, bits 63..61 = 0,
 *   bits 59..16 = owning library 44-bit generation, bits 15..0 = 1-based slot id.
 */
#define XB_PACK_HTTP_HANDLE_TAG     (1ULL << 62)
#define XB_PACK_SLOT_MASK           0xFFULL
#define XB_PACK_GEN_SHIFT           8u
#define XB_PACK_GEN_MASK            0xFFFFFFULL
#define XB_PACK_PORT_SHIFT          32u
#define XB_PACK_PORT_MASK           0xFFFFULL
#define XB_PACK_RESERVED_MASK       ((1ULL << 63) | (0x3FFFULL << 48))

#define XB_LIB_HANDLE_TAG           (1ULL << 61)
#define XB_FN_HANDLE_TAG            (1ULL << 60)
#define XB_LIB_SLOT_MASK            0xFFFFULL
#define XB_LIB_GEN_SHIFT            16u
#define XB_LIB_GEN_MASK             0x0FFFFFFFFFFFULL
#define XB_LIB_RESERVED_MASK        ((1ULL << 63) | XB_PACK_HTTP_HANDLE_TAG | XB_FN_HANDLE_TAG)
#define XB_FN_RESERVED_MASK         ((1ULL << 63) | XB_PACK_HTTP_HANDLE_TAG | XB_LIB_HANDLE_TAG)
#define XB_ANY_HANDLE_TAG_MASK      ((1ULL << 63) | XB_PACK_HTTP_HANDLE_TAG | XB_LIB_HANDLE_TAG | XB_FN_HANDLE_TAG)
#define XB_LIB_INITIAL_CAP          32u
#define XB_LIB_MAX_SLOTS            65535u

#define XB_PACK_HTTP_MAX_SLOTS      16
#define XB_PACK_ZIP_MAX_BYTES       (64u * 1024u * 1024u)
#define XB_PACK_MANIFEST_MAX        (4u * 1024u * 1024u)
#define XB_PACK_REQ_MAX_BYTES       4096u
#define XB_PACK_SHA1_BUF_LEN        65u
#define XB_PACK_IO_CHUNK_BYTES      65536u
#define XB_PACK_POLL_SLICE_MS       50u
#define XB_PACK_READ_DEADLINE_MS    2000u
#define XB_PACK_WRITE_IDLE_MS       2000u
#define XB_PACK_WRITE_DEADLINE_MS   30000u
#define XB_PACK_DRAIN_MAX_BYTES     8192u
#define XB_PACK_DRAIN_DEADLINE_MS   250u
#define XB_PACK_SHUTDOWN_DEADLINE_MS 5000u

#ifdef _WIN32
#define XB_HOT_TLS XB_W32_TLS
typedef SOCKET xb_sock_t;
#define XB_INVALID_SOCK INVALID_SOCKET
#define xb_close_sock(s) closesocket(s)
#define xb_shutdown_wr(s) shutdown((s), SD_SEND)
#else
#define XB_HOT_TLS _Thread_local
typedef int xb_sock_t;
#define XB_INVALID_SOCK (-1)
#define xb_close_sock(s) close(s)
#define xb_shutdown_wr(s) shutdown((s), SHUT_WR)
#ifdef MSG_NOSIGNAL
#define XB_SEND_FLAGS MSG_NOSIGNAL
#else
#define XB_SEND_FLAGS 0
#endif
#endif

static XB_HOT_TLS char g_xb_hot_last_error[512];

static void xb_hot_set_error(const char *msg) {
    snprintf(g_xb_hot_last_error, sizeof(g_xb_hot_last_error), "%s",
             (msg && msg[0] != '\0') ? msg : "unknown dynamic loader error");
}

static void xb_hot_clear_error(void) {
    g_xb_hot_last_error[0] = '\0';
}

/* ------------------------------------------------------------------------- */
/* Best-effort fault containment (NOT in-process native code isolation)      */
/* ------------------------------------------------------------------------- */

#ifdef _WIN32

static int32_t xb_hot_call_guarded(xb_hot_on_event_fn fn, uint64_t ctx_handle) {
    return xb_w32_call_guarded(fn, ctx_handle, g_xb_hot_last_error, sizeof(g_xb_hot_last_error));
}

static int xb_hot_call_abi_guarded(xb_hot_abi_fn fn, uint32_t *out_ver) {
    return xb_w32_call_abi_guarded(fn, out_ver, g_xb_hot_last_error, sizeof(g_xb_hot_last_error));
}

static int xb_trap_pin_lib(void) {
    return 0;
}

static void xb_trap_unpin_lib(void) {
}

#else

#define XB_TRAP_MAX_DEPTH 16

#if defined(SA_RESTORER)
#define XB_SIGACTION_IGNORED_FLAGS ((unsigned int)SA_RESTORER)
#elif defined(__linux__) && (defined(__x86_64__) || defined(__i386__))
/* glibc's x86/x86_64 <signal.h> omits SA_RESTORER, while Linux UAPI
 * <asm/signal.h> defines SA_RESTORER as 0x04000000 and glibc sets it on
 * sigaction() installs so queries/oldact carry this bit. */
#define XB_SIGACTION_IGNORED_FLAGS 0x04000000u
#else
#define XB_SIGACTION_IGNORED_FLAGS 0u
#endif

typedef struct {
    sigjmp_buf jmp;
    volatile sig_atomic_t active;
    volatile sig_atomic_t caught_sig;
} xb_trap_frame_t;

typedef struct {
    struct sigaction sa;
    int has_mask;
} xb_trap_prev_slot_t;

static _Thread_local xb_trap_frame_t g_xb_trap_frames[XB_TRAP_MAX_DEPTH];
static _Thread_local volatile sig_atomic_t g_xb_trap_depth = 0;

static const int g_xb_trap_sigs[] = {
    SIGSEGV,
    SIGBUS,
    SIGFPE,
    SIGILL,
    SIGTRAP,
};
#define XB_TRAP_SIG_COUNT (sizeof(g_xb_trap_sigs) / sizeof(g_xb_trap_sigs[0]))

/* Lock ordering: whenever both locks are needed, acquire g_lib_mu before
 * g_xb_trap_mu. */
static pthread_mutex_t g_xb_trap_mu = PTHREAD_MUTEX_INITIALIZER;
static size_t g_xb_trap_refcount = 0;
static size_t g_xb_trap_lib_pins = 0;
static int g_xb_trap_installed[XB_TRAP_SIG_COUNT];
static struct sigaction g_xb_trap_expected[XB_TRAP_SIG_COUNT];
/* Double-buffered previous sigaction slots published with release/acquire so
 * xb_hot_trap_handler can chain without locking. */
static xb_trap_prev_slot_t g_xb_trap_prev[XB_TRAP_SIG_COUNT][2];
static atomic_int g_xb_trap_prev_idx[XB_TRAP_SIG_COUNT];
static atomic_int g_xb_trap_prev_ready[XB_TRAP_SIG_COUNT];

static const char *xb_signal_name(int sig) {
    switch (sig) {
        case SIGSEGV: return "SIGSEGV";
        case SIGBUS:  return "SIGBUS";
        case SIGFPE:  return "SIGFPE";
        case SIGILL:  return "SIGILL";
        case SIGTRAP: return "SIGTRAP";
        default:      return "UNKNOWN";
    }
}

static int xb_trap_sig_index(int sig) {
    for (size_t i = 0; i < XB_TRAP_SIG_COUNT; i++) {
        if (g_xb_trap_sigs[i] == sig) {
            return (int)i;
        }
    }
    return -1;
}

static int xb_sigset_limit(void) {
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

static int xb_sigset_is_empty(const sigset_t *set) {
#if defined(__linux__) && defined(__GLIBC__)
    return sigisemptyset(set) != 0;
#else
    int limit = xb_sigset_limit();
    for (int sig = 1; sig < limit; sig++) {
        if (sig == SIGKILL || sig == SIGSTOP) {
            continue;
        }
        if (sigismember(set, sig) > 0) {
            return 0;
        }
    }
    return 1;
#endif
}

static int xb_sigset_equal(const sigset_t *a, const sigset_t *b) {
#if defined(__linux__) && defined(__GLIBC__)
    if (sigisemptyset(a) && sigisemptyset(b)) {
        return 1;
    }
#endif
    int limit = xb_sigset_limit();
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
            return 0;
        }
    }
    return 1;
}

static int xb_sigaction_equal_semantic(const struct sigaction *a, const struct sigaction *b) {
    unsigned int a_flags = (unsigned int)a->sa_flags & ~XB_SIGACTION_IGNORED_FLAGS;
    unsigned int b_flags = (unsigned int)b->sa_flags & ~XB_SIGACTION_IGNORED_FLAGS;
    if (a_flags != b_flags) {
        return 0;
    }
    if ((a_flags & (unsigned int)SA_SIGINFO) != 0u) {
        if (a->sa_sigaction != b->sa_sigaction) {
            return 0;
        }
    } else {
        if (a->sa_handler != b->sa_handler) {
            return 0;
        }
    }
    return xb_sigset_equal(&a->sa_mask, &b->sa_mask);
}

static void xb_hot_trap_handler(int sig, siginfo_t *info, void *ucontext);

static int xb_sigaction_is_self_fn(const struct sigaction *a) {
    return (a->sa_flags & SA_SIGINFO) != 0 && a->sa_sigaction == xb_hot_trap_handler;
}

static void xb_trap_publish_prev_locked(size_t i, const struct sigaction *prev) {
    int cur_idx = atomic_load_explicit(&g_xb_trap_prev_idx[i], memory_order_relaxed) & 1;
    int next_idx = 1 - cur_idx;
    g_xb_trap_prev[i][next_idx].sa = *prev;
    g_xb_trap_prev[i][next_idx].has_mask = !xb_sigset_is_empty(&prev->sa_mask);
    atomic_store_explicit(&g_xb_trap_prev_idx[i], next_idx, memory_order_release);
    atomic_store_explicit(&g_xb_trap_prev_ready[i], 1, memory_order_release);
}

static void xb_trap_restore_locked(void) {
    for (size_t i = 0; i < XB_TRAP_SIG_COUNT; i++) {
        if (!g_xb_trap_installed[i]) {
            continue;
        }
        struct sigaction cur;
        memset(&cur, 0, sizeof(cur));
        if (sigaction(g_xb_trap_sigs[i], NULL, &cur) == 0 &&
            xb_sigaction_equal_semantic(&cur, &g_xb_trap_expected[i])) {
            int cur_idx = atomic_load_explicit(&g_xb_trap_prev_idx[i], memory_order_relaxed) & 1;
            if (atomic_load_explicit(&g_xb_trap_prev_ready[i], memory_order_acquire) &&
                !xb_sigaction_is_self_fn(&g_xb_trap_prev[i][cur_idx].sa)) {
                (void)sigaction(g_xb_trap_sigs[i], &g_xb_trap_prev[i][cur_idx].sa, NULL);
            }
        }
        /* Keep g_xb_trap_prev_ready[i] intact so a signal already entering
         * xb_hot_trap_handler can still chain safely after uninstall. */
        g_xb_trap_installed[i] = 0;
    }
}

static int xb_trap_pin_lib(void) {
    pthread_mutex_lock(&g_xb_trap_mu);
    if (g_xb_trap_lib_pins == SIZE_MAX) {
        pthread_mutex_unlock(&g_xb_trap_mu);
        return -1;
    }
    g_xb_trap_lib_pins++;
    pthread_mutex_unlock(&g_xb_trap_mu);
    return 0;
}

static void xb_trap_unpin_lib(void) {
    pthread_mutex_lock(&g_xb_trap_mu);
    if (g_xb_trap_lib_pins > 0) {
        g_xb_trap_lib_pins--;
    }
    if (g_xb_trap_lib_pins == 0 && g_xb_trap_refcount == 0) {
        xb_trap_restore_locked();
    }
    pthread_mutex_unlock(&g_xb_trap_mu);
}

static void xb_chain_prev_handler(int sig, siginfo_t *info, void *ucontext) {
    int saved_errno = errno;
    int idx = xb_trap_sig_index(sig);
    if (idx >= 0 && atomic_load_explicit(&g_xb_trap_prev_ready[idx], memory_order_acquire)) {
        int slot_idx = atomic_load_explicit(&g_xb_trap_prev_idx[idx], memory_order_acquire);
        const xb_trap_prev_slot_t *prev_slot = &g_xb_trap_prev[idx][slot_idx & 1];
        const struct sigaction *prev = &prev_slot->sa;
        if ((prev->sa_flags & SA_SIGINFO) != 0) {
            if (prev->sa_sigaction != NULL && prev->sa_sigaction != xb_hot_trap_handler) {
                if (prev_slot->has_mask) {
                    sigset_t old_mask;
                    pthread_sigmask(SIG_BLOCK, &prev->sa_mask, &old_mask);
                    errno = saved_errno;
                    prev->sa_sigaction(sig, info, ucontext);
                    int post_errno = errno;
                    pthread_sigmask(SIG_SETMASK, &old_mask, NULL);
                    errno = post_errno;
                } else {
                    errno = saved_errno;
                    prev->sa_sigaction(sig, info, ucontext);
                }
                return;
            }
        } else {
            if (prev->sa_handler == SIG_IGN) {
                errno = saved_errno;
                return;
            }
            if (prev->sa_handler != SIG_DFL && prev->sa_handler != NULL) {
                if (prev_slot->has_mask) {
                    sigset_t old_mask;
                    pthread_sigmask(SIG_BLOCK, &prev->sa_mask, &old_mask);
                    errno = saved_errno;
                    prev->sa_handler(sig);
                    int post_errno = errno;
                    pthread_sigmask(SIG_SETMASK, &old_mask, NULL);
                    errno = post_errno;
                } else {
                    errno = saved_errno;
                    prev->sa_handler(sig);
                }
                return;
            }
        }
    }

    struct sigaction dfl;
    memset(&dfl, 0, sizeof(dfl));
    dfl.sa_handler = SIG_DFL;
    sigemptyset(&dfl.sa_mask);
    sigaction(sig, &dfl, NULL);

    sigset_t unblk;
    sigemptyset(&unblk);
    sigaddset(&unblk, sig);
    pthread_sigmask(SIG_UNBLOCK, &unblk, NULL);

    errno = saved_errno;
    raise(sig);
}

static void xb_hot_trap_handler(int sig, siginfo_t *info, void *ucontext) {
    sig_atomic_t d = g_xb_trap_depth;
    if (d > XB_TRAP_MAX_DEPTH) {
        d = XB_TRAP_MAX_DEPTH;
    }
    if (d > 0) {
        xb_trap_frame_t *frame = &g_xb_trap_frames[d - 1];
        if (frame->active) {
            frame->active = 0;
            frame->caught_sig = sig;
            atomic_signal_fence(memory_order_seq_cst);
            g_xb_trap_depth = d - 1;
            atomic_signal_fence(memory_order_seq_cst);
            siglongjmp(frame->jmp, sig != 0 ? sig : 1);
        }
    }
    xb_chain_prev_handler(sig, info, ucontext);
}

static int xb_trap_acquire_handlers(void) {
    pthread_mutex_lock(&g_xb_trap_mu);
    if (g_xb_trap_refcount == SIZE_MAX) {
        pthread_mutex_unlock(&g_xb_trap_mu);
        xb_hot_set_error("trap handler reference count overflow");
        return -1;
    }
    if (g_xb_trap_refcount == 0) {
        for (size_t i = 0; i < XB_TRAP_SIG_COUNT; i++) {
            struct sigaction cur;
            memset(&cur, 0, sizeof(cur));
            if (sigaction(g_xb_trap_sigs[i], NULL, &cur) != 0) {
                g_xb_trap_installed[i] = 0;
                continue;
            }
            if (g_xb_trap_installed[i] &&
                xb_sigaction_equal_semantic(&cur, &g_xb_trap_expected[i])) {
                continue;
            }
            if (xb_sigaction_is_self_fn(&cur)) {
                /* Never store xb_hot_trap_handler as prev, and release ownership
                 * so external flag/mask edits to our handler are not blunted. */
                g_xb_trap_installed[i] = 0;
                continue;
            }

            /* Publish cur before installing so an unguarded thread faulting
             * in the install-to-publish window chains to the right handler. */
            xb_trap_publish_prev_locked(i, &cur);

            struct sigaction sa;
            memset(&sa, 0, sizeof(sa));
            sa.sa_sigaction = xb_hot_trap_handler;
            sigemptyset(&sa.sa_mask);
            sa.sa_flags = SA_SIGINFO;
#ifdef SA_ONSTACK
            sa.sa_flags = (int)((unsigned int)sa.sa_flags |
                                ((unsigned int)cur.sa_flags & (unsigned int)SA_ONSTACK));
#endif

            struct sigaction actual_prev;
            memset(&actual_prev, 0, sizeof(actual_prev));
            if (sigaction(g_xb_trap_sigs[i], &sa, &actual_prev) == 0) {
                g_xb_trap_expected[i] = sa;
                g_xb_trap_installed[i] = 1;
                if (!xb_sigaction_is_self_fn(&actual_prev)) {
                    int prev_idx = atomic_load_explicit(&g_xb_trap_prev_idx[i], memory_order_relaxed) & 1;
                    if (!atomic_load_explicit(&g_xb_trap_prev_ready[i], memory_order_relaxed) ||
                        !xb_sigaction_equal_semantic(&actual_prev, &g_xb_trap_prev[i][prev_idx].sa)) {
                        xb_trap_publish_prev_locked(i, &actual_prev);
                    }
                }
            } else {
                g_xb_trap_installed[i] = 0;
            }
        }
    }
    g_xb_trap_refcount++;
    pthread_mutex_unlock(&g_xb_trap_mu);
    return 0;
}

static void xb_trap_release_handlers(void) {
    pthread_mutex_lock(&g_xb_trap_mu);
    if (g_xb_trap_refcount == 0) {
        pthread_mutex_unlock(&g_xb_trap_mu);
        return;
    }
    g_xb_trap_refcount--;
    if (g_xb_trap_refcount == 0 && g_xb_trap_lib_pins == 0) {
        xb_trap_restore_locked();
    }
    pthread_mutex_unlock(&g_xb_trap_mu);
}

static int32_t xb_hot_call_guarded(xb_hot_on_event_fn fn, uint64_t ctx_handle) {
    sig_atomic_t depth = g_xb_trap_depth;
    if (depth < 0 || depth >= XB_TRAP_MAX_DEPTH) {
        xb_hot_set_error("plugin trap guard nesting depth exceeded");
        return -100;
    }
    if (xb_trap_acquire_handlers() != 0) {
        return -100;
    }

    xb_trap_frame_t *frame = &g_xb_trap_frames[depth];
    frame->active = 0;
    frame->caught_sig = 0;
    int jmp_val = sigsetjmp(frame->jmp, 1);
    int32_t result;
    if (jmp_val == 0) {
        frame->active = 1;
        atomic_signal_fence(memory_order_seq_cst);
        g_xb_trap_depth = depth + 1;
        atomic_signal_fence(memory_order_seq_cst);
        result = fn(ctx_handle);
        atomic_signal_fence(memory_order_seq_cst);
        g_xb_trap_depth = depth;
        atomic_signal_fence(memory_order_seq_cst);
        frame->active = 0;
        atomic_signal_fence(memory_order_seq_cst);
    } else {
        atomic_signal_fence(memory_order_seq_cst);
        g_xb_trap_depth = depth;
        atomic_signal_fence(memory_order_seq_cst);
        frame->active = 0;
        atomic_signal_fence(memory_order_seq_cst);
        int sig = (int)frame->caught_sig;
        if (sig <= 0) {
            sig = jmp_val;
        }
        char buf[160];
        snprintf(buf, sizeof(buf), "plugin trapped with signal %s (sig=%d)",
                 xb_signal_name(sig), sig);
        xb_hot_set_error(buf);
        result = -100 - sig;
    }

    xb_trap_release_handlers();
    return result;
}

static int xb_hot_call_abi_guarded(xb_hot_abi_fn fn, uint32_t *out_ver) {
    sig_atomic_t depth = g_xb_trap_depth;
    if (depth < 0 || depth >= XB_TRAP_MAX_DEPTH) {
        xb_hot_set_error("plugin trap guard nesting depth exceeded");
        *out_ver = 0;
        return 1;
    }
    if (xb_trap_acquire_handlers() != 0) {
        *out_ver = 0;
        return 1;
    }

    xb_trap_frame_t *frame = &g_xb_trap_frames[depth];
    frame->active = 0;
    frame->caught_sig = 0;
    int jmp_val = sigsetjmp(frame->jmp, 1);
    int trapped = 0;
    if (jmp_val == 0) {
        frame->active = 1;
        atomic_signal_fence(memory_order_seq_cst);
        g_xb_trap_depth = depth + 1;
        atomic_signal_fence(memory_order_seq_cst);
        *out_ver = fn();
        atomic_signal_fence(memory_order_seq_cst);
        g_xb_trap_depth = depth;
        atomic_signal_fence(memory_order_seq_cst);
        frame->active = 0;
        atomic_signal_fence(memory_order_seq_cst);
    } else {
        atomic_signal_fence(memory_order_seq_cst);
        g_xb_trap_depth = depth;
        atomic_signal_fence(memory_order_seq_cst);
        frame->active = 0;
        atomic_signal_fence(memory_order_seq_cst);
        int sig = (int)frame->caught_sig;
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

    xb_trap_release_handlers();
    return trapped;
}

#endif /* _WIN32 */

/* ------------------------------------------------------------------------- */
/* Opaque dynamic-library handle table with generation & in-flight tracking  */
/* ------------------------------------------------------------------------- */

typedef struct {
    int active;
    int closing;
    uint32_t open_refs;
    uint32_t in_flight;
    uint64_t generation;
    uint64_t handle;
    void *raw;
    xb_hot_on_event_fn on_event_fn;
} xb_lib_slot_t;

#ifdef _WIN32
static SRWLOCK g_lib_mu = SRWLOCK_INIT;
#define xb_lib_lock()   AcquireSRWLockExclusive(&g_lib_mu)
#define xb_lib_unlock() ReleaseSRWLockExclusive(&g_lib_mu)
#else
static pthread_mutex_t g_lib_mu = PTHREAD_MUTEX_INITIALIZER;
#define xb_lib_lock()   pthread_mutex_lock(&g_lib_mu)
#define xb_lib_unlock() pthread_mutex_unlock(&g_lib_mu)
#endif

static xb_lib_slot_t *g_lib_slots = NULL;
static size_t g_lib_cap = 0;
static uint64_t g_lib_next_gen = 1ULL;

/* Some runtime images register thread-exit callbacks. A successful OS open
 * pins its image until process exit, even for a rejected ABI probe. Reserve
 * before dlopen/LoadLibrary, without holding the registry lock across it. */
#define XB_HOT_RESIDENT_LIMIT 1024u
static size_t g_resident_opens;

static void *xb_hot_dlopen_raw(const char *path, char *err_buf, size_t err_cap) {
#ifdef _WIN32
    return xb_w32_dlopen(path, err_buf, err_cap);
#else
    dlerror();
    void *h = dlopen(path, RTLD_NOW | RTLD_LOCAL);
    if (!h) {
        const char *err = dlerror();
        if (err_buf && err_cap > 0) {
            snprintf(err_buf, err_cap, "%s",
                     (err && err[0] != '\0') ? err : "dlopen failed");
        }
    }
    return h;
#endif
}

static void *xb_hot_dlsym_raw(void *raw, const char *symbol, char *err_buf, size_t err_cap) {
#ifdef _WIN32
    return xb_w32_dlsym(raw, symbol, err_buf, err_cap);
#else
    dlerror();
    void *sym = dlsym(raw, symbol);
    const char *err = dlerror();
    if (!sym || err != NULL) {
        if (err_buf && err_cap > 0) {
            if (err && err[0] != '\0') {
                snprintf(err_buf, err_cap, "%s", err);
            } else {
                snprintf(err_buf, err_cap, "missing symbol %s",
                         (symbol && symbol[0] != '\0') ? symbol : "(null)");
            }
        }
        return NULL;
    }
    return sym;
#endif
}

static uint64_t xb_lib_register_raw(void *raw) {
    xb_lib_lock();

    /* Preserve same-handle deduplication when dlopen/LoadLibraryW returns an
     * already-tracked active image handle so reload refcounting stays exact. */
    for (size_t i = 0; i < g_lib_cap; i++) {
        xb_lib_slot_t *slot = &g_lib_slots[i];
        if (slot->active && !slot->closing && slot->raw == raw) {
            if (slot->open_refs == UINT32_MAX) {
                xb_lib_unlock();
                xb_hot_set_error("library handle open reference overflow");
                return 0;
            }
            slot->open_refs++;
            uint64_t existing = slot->handle;
            xb_lib_unlock();
            return existing;
        }
    }

    /* Fail closed on exhausted generation space before growing the slot table
     * so failed opens never allocate needlessly or wrap back to generation 1. */
    if (g_lib_next_gen == 0 || g_lib_next_gen > XB_LIB_GEN_MASK) {
        xb_lib_unlock();
        xb_hot_set_error("library handle generation space exhausted");
        return 0;
    }

    size_t idx = g_lib_cap;
    for (size_t i = 0; i < g_lib_cap; i++) {
        if (!g_lib_slots[i].active) {
            idx = i;
            break;
        }
    }
    if (idx == g_lib_cap) {
        if (g_lib_cap >= XB_LIB_MAX_SLOTS) {
            xb_lib_unlock();
            xb_hot_set_error("no free dynamic library handle slots");
            return 0;
        }
        size_t new_cap = (g_lib_cap == 0) ? XB_LIB_INITIAL_CAP : (g_lib_cap * 2u);
        if (new_cap > XB_LIB_MAX_SLOTS) {
            new_cap = XB_LIB_MAX_SLOTS;
        }
        xb_lib_slot_t *grown = (xb_lib_slot_t *)realloc(g_lib_slots, new_cap * sizeof(*grown));
        if (!grown) {
            xb_lib_unlock();
            xb_hot_set_error("out of memory growing library handle table");
            return 0;
        }
        memset(grown + g_lib_cap, 0, (new_cap - g_lib_cap) * sizeof(*grown));
        g_lib_slots = grown;
        g_lib_cap = new_cap;
    }

    if (xb_trap_pin_lib() != 0) {
        xb_lib_unlock();
        xb_hot_set_error("trap handler library pin count overflow");
        return 0;
    }

    uint64_t gen = g_lib_next_gen;
    g_lib_next_gen = gen + 1ULL;
    uint32_t slot_id = (uint32_t)(idx + 1u);
    uint64_t handle = XB_LIB_HANDLE_TAG | (gen << XB_LIB_GEN_SHIFT) | (uint64_t)slot_id;

    xb_lib_slot_t *slot = &g_lib_slots[idx];
    memset(slot, 0, sizeof(*slot));
    slot->active = 1;
    slot->open_refs = 1u;
    slot->generation = gen;
    slot->handle = handle;
    slot->raw = raw;

    xb_lib_unlock();
    return handle;
}

static int xb_lib_parse_handle(uint64_t handle, size_t *out_idx, uint64_t *out_gen) {
    if (handle == 0) {
        xb_hot_set_error("null library handle");
        return -1;
    }
    if ((handle & XB_PACK_HTTP_HANDLE_TAG) != 0) {
        xb_hot_set_error("pack HTTP server handle is not a library handle");
        return -1;
    }
    if ((handle & XB_FN_HANDLE_TAG) != 0) {
        xb_hot_set_error("callable function handle is not a library handle");
        return -1;
    }
    if ((handle & XB_LIB_RESERVED_MASK) != 0 || (handle & XB_LIB_HANDLE_TAG) == 0) {
        xb_hot_set_error("invalid library handle kind");
        return -1;
    }
    uint32_t slot_id = (uint32_t)(handle & XB_LIB_SLOT_MASK);
    uint64_t gen = (handle >> XB_LIB_GEN_SHIFT) & XB_LIB_GEN_MASK;
    if (slot_id == 0 || slot_id > XB_LIB_MAX_SLOTS || gen == 0) {
        xb_hot_set_error("invalid library handle");
        return -1;
    }
    *out_idx = (size_t)(slot_id - 1u);
    *out_gen = gen;
    return 0;
}

static int xb_fn_parse_handle(uint64_t handle, size_t *out_idx, uint64_t *out_gen) {
    if (handle == 0) {
        xb_hot_set_error("null plugin function handle");
        return -1;
    }
    if ((handle & XB_PACK_HTTP_HANDLE_TAG) != 0) {
        xb_hot_set_error("pack HTTP server handle is not a callable function handle");
        return -1;
    }
    if ((handle & XB_LIB_HANDLE_TAG) != 0) {
        xb_hot_set_error("library handle is not a callable function handle");
        return -1;
    }
    if ((handle & XB_FN_RESERVED_MASK) != 0 || (handle & XB_FN_HANDLE_TAG) == 0) {
        xb_hot_set_error("invalid callable function handle kind");
        return -1;
    }
    uint32_t slot_id = (uint32_t)(handle & XB_LIB_SLOT_MASK);
    uint64_t gen = (handle >> XB_LIB_GEN_SHIFT) & XB_LIB_GEN_MASK;
    if (slot_id == 0 || slot_id > XB_LIB_MAX_SLOTS || gen == 0) {
        xb_hot_set_error("invalid callable function handle");
        return -1;
    }
    *out_idx = (size_t)(slot_id - 1u);
    *out_gen = gen;
    return 0;
}

static int xb_lib_acquire(uint64_t handle, size_t *out_idx, void **out_raw) {
    size_t idx = 0;
    uint64_t gen = 0;
    if (xb_lib_parse_handle(handle, &idx, &gen) != 0) {
        return -1;
    }
    xb_lib_lock();
    if (idx >= g_lib_cap) {
        xb_lib_unlock();
        xb_hot_set_error("unknown library handle");
        return -1;
    }
    xb_lib_slot_t *slot = &g_lib_slots[idx];
    if (!slot->active || slot->generation != gen || slot->handle != handle || !slot->raw) {
        xb_lib_unlock();
        xb_hot_set_error("stale or closed library handle");
        return -1;
    }
    if (slot->closing) {
        xb_lib_unlock();
        xb_hot_set_error("stale or closed library handle");
        return -1;
    }
    if (slot->in_flight == UINT32_MAX) {
        xb_lib_unlock();
        xb_hot_set_error("library handle in-flight reference overflow");
        return -1;
    }
    slot->in_flight++;
    *out_idx = idx;
    *out_raw = slot->raw;
    xb_lib_unlock();
    return 0;
}

static int xb_lib_acquire_fn(
    uint64_t fn_handle,
    size_t *out_idx,
    xb_hot_on_event_fn *out_fn
) {
    size_t idx = 0;
    uint64_t gen = 0;
    if (xb_fn_parse_handle(fn_handle, &idx, &gen) != 0) {
        return -1;
    }
    xb_lib_lock();
    if (idx >= g_lib_cap) {
        xb_lib_unlock();
        xb_hot_set_error("unknown callable function handle");
        return -1;
    }
    xb_lib_slot_t *slot = &g_lib_slots[idx];
    if (!slot->active || slot->generation != gen || !slot->raw) {
        xb_lib_unlock();
        xb_hot_set_error("stale or closed callable function handle");
        return -1;
    }
    if (slot->closing || slot->on_event_fn == NULL) {
        xb_lib_unlock();
        xb_hot_set_error("stale or closed callable function handle");
        return -1;
    }
    if (slot->in_flight == UINT32_MAX) {
        xb_lib_unlock();
        xb_hot_set_error("library handle in-flight reference overflow");
        return -1;
    }
    slot->in_flight++;
    *out_idx = idx;
    *out_fn = slot->on_event_fn;
    xb_lib_unlock();
    return 0;
}

static void xb_lib_release(size_t idx) {
    xb_lib_lock();
    /* The acquire pin prevents slot reuse until the final call returns. */
    xb_lib_slot_t *slot = &g_lib_slots[idx];
    if (--slot->in_flight == 0 && slot->closing) {
        memset(slot, 0, sizeof(*slot));
        xb_trap_unpin_lib();
    }
    xb_lib_unlock();
}

uint64_t xb_hot_open(const char *path) {
    xb_hot_clear_error();
    if (!path || path[0] == '\0') {
        xb_hot_set_error("empty plugin path");
        return 0;
    }
    xb_lib_lock();
    if (g_resident_opens >= XB_HOT_RESIDENT_LIMIT) {
        xb_lib_unlock();
        xb_hot_set_error("resident plugin budget reached; restart required");
        return 0;
    }
    ++g_resident_opens;
    xb_lib_unlock();
    void *h = xb_hot_dlopen_raw(path, g_xb_hot_last_error, sizeof(g_xb_hot_last_error));
    if (!h) {
        xb_lib_lock();
        --g_resident_opens;
        xb_lib_unlock();
        if (g_xb_hot_last_error[0] == '\0') {
            xb_hot_set_error("dlopen failed");
        }
        return 0;
    }
    return xb_lib_register_raw(h);
}

uint32_t xb_hot_abi_version(uint64_t lib_handle) {
    xb_hot_clear_error();
    size_t slot_idx = 0;
    void *raw = NULL;
    if (xb_lib_acquire(lib_handle, &slot_idx, &raw) != 0) {
        return 0;
    }

    uint32_t result = 0;
    char sym_err[512];
    sym_err[0] = '\0';
    void *sym = xb_hot_dlsym_raw(raw, "xb_plugin_abi_version", sym_err, sizeof(sym_err));
    if (sym) {
        xb_hot_abi_fn fn = (xb_hot_abi_fn)(uintptr_t)sym;
        uint32_t ver = 0;
        if (xb_hot_call_abi_guarded(fn, &ver) == 0) {
            if (ver == 0) {
                xb_hot_set_error("xb_plugin_abi_version returned 0");
            }
            result = ver;
        }
        xb_lib_release(slot_idx);
        return result;
    }
    /* Blood --emit dylib roots a single @export entry: probe via ctx_handle == 0
       which must return HOT_ABI_VERSION (0x58420002) or HOT_ABI_VERSION_SCHEMA (0x58420102). */
    void *ev_sym = xb_hot_dlsym_raw(
        raw, "xb_plugin_on_event", g_xb_hot_last_error, sizeof(g_xb_hot_last_error));
    if (!ev_sym) {
        if (g_xb_hot_last_error[0] == '\0') {
            xb_hot_set_error("missing symbol xb_plugin_on_event");
        }
        xb_lib_release(slot_idx);
        return 0;
    }
    xb_hot_on_event_fn ev_fn = (xb_hot_on_event_fn)(uintptr_t)ev_sym;
    int32_t probed = xb_hot_call_guarded(ev_fn, 0);
    if (probed <= -100) {
        /* Trap error already recorded by xb_hot_call_guarded. */
        result = 0;
    } else if (probed <= 0) {
        xb_hot_set_error("plugin ABI probe returned non-positive version");
        result = 0;
    } else {
        result = (uint32_t)probed;
    }
    xb_lib_release(slot_idx);
    return result;
}

uint64_t xb_hot_resolve_on_event(uint64_t lib_handle) {
    xb_hot_clear_error();
    size_t slot_idx = 0;
    void *raw = NULL;
    if (xb_lib_acquire(lib_handle, &slot_idx, &raw) != 0) {
        return 0;
    }
    void *sym = xb_hot_dlsym_raw(
        raw, "xb_plugin_on_event", g_xb_hot_last_error, sizeof(g_xb_hot_last_error));
    if (!sym) {
        if (g_xb_hot_last_error[0] == '\0') {
            xb_hot_set_error("missing symbol xb_plugin_on_event");
        }
        xb_lib_release(slot_idx);
        return 0;
    }

    uint64_t fn_handle = 0;
    xb_lib_lock();
    if (slot_idx < g_lib_cap) {
        xb_lib_slot_t *slot = &g_lib_slots[slot_idx];
        if (slot->active && !slot->closing && slot->handle == lib_handle) {
            slot->on_event_fn = (xb_hot_on_event_fn)(uintptr_t)sym;
            fn_handle = XB_FN_HANDLE_TAG |
                (slot->generation << XB_LIB_GEN_SHIFT) |
                (uint64_t)(slot_idx + 1u);
        }
    }
    xb_lib_unlock();

    if (fn_handle == 0) {
        xb_hot_set_error("stale or closed library handle");
    }
    xb_lib_release(slot_idx);
    return fn_handle;
}

int32_t xb_hot_invoke_on_event(uint64_t fn_ptr, uint64_t ctx_handle) {
    xb_hot_clear_error();
    if (!fn_ptr || !ctx_handle) {
        xb_hot_set_error(!fn_ptr ? "null plugin function pointer" : "null context handle");
        return -1;
    }
    size_t slot_idx = 0;
    xb_hot_on_event_fn fn = NULL;
    if (xb_lib_acquire_fn(fn_ptr, &slot_idx, &fn) != 0) {
        return -1;
    }
    int32_t rc = xb_hot_call_guarded(fn, ctx_handle);
    xb_lib_release(slot_idx);
    return rc;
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
    if ((fn_ptr & XB_FN_HANDLE_TAG) != 0) {
        size_t slot_idx = 0;
        xb_hot_on_event_fn fn = NULL;
        if (xb_lib_acquire_fn(fn_ptr, &slot_idx, &fn) != 0) {
            return -1;
        }
        int32_t rc = fn(ctx_handle);
        xb_lib_release(slot_idx);
        return rc;
    }
    if ((fn_ptr & XB_ANY_HANDLE_TAG_MASK) != 0) {
        xb_hot_set_error("invalid tagged handle passed to invoke_unguarded");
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
    size_t idx = 0;
    uint64_t gen = 0;
    if (xb_lib_parse_handle(lib_handle, &idx, &gen) != 0) {
        return -1;
    }

    xb_lib_lock();
    if (idx >= g_lib_cap) {
        xb_lib_unlock();
        xb_hot_set_error("unknown library handle");
        return -1;
    }
    xb_lib_slot_t *slot = &g_lib_slots[idx];
    if (!slot->active || slot->generation != gen || slot->handle != lib_handle) {
        xb_lib_unlock();
        xb_hot_set_error("stale or closed library handle");
        return -1;
    }
    if (slot->closing || slot->open_refs == 0) {
        xb_lib_unlock();
        xb_hot_set_error("stale or closed library handle");
        return -1;
    }

    if (--slot->open_refs == 0) {
        if (slot->in_flight == 0) {
            memset(slot, 0, sizeof(*slot));
            xb_trap_unpin_lib();
        } else {
            slot->closing = 1;
        }
    }
    xb_lib_unlock();
    return 0;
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
    int shutdown_timed_out;
#ifdef _WIN32
    volatile LONG stop_flag;
    HANDLE thread;
#else
    atomic_int stop_flag;
    int thread_exited;
    int wake_read_fd;
    int wake_write_fd;
    pthread_t thread;
#endif
    xb_sock_t listen_fd;
    uint16_t port;
    uint32_t generation;
    uint64_t handle;
    uint8_t *pack_bytes;
    size_t pack_len;
    uint8_t *manifest_bytes;
    size_t manifest_len;
    char sha1_hex[XB_PACK_SHA1_BUF_LEN];
    char sha1_path[XB_PACK_SHA1_BUF_LEN + 16];
} xb_pack_http_slot_t;

#ifdef _WIN32
static SRWLOCK g_pack_http_mu = SRWLOCK_INIT;
#define xb_pack_lock()   AcquireSRWLockExclusive(&g_pack_http_mu)
#define xb_pack_unlock() ReleaseSRWLockExclusive(&g_pack_http_mu)
#else
static pthread_mutex_t g_pack_http_mu = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t g_pack_http_cv = PTHREAD_COND_INITIALIZER;
#define xb_pack_lock()   pthread_mutex_lock(&g_pack_http_mu)
#define xb_pack_unlock() pthread_mutex_unlock(&g_pack_http_mu)
#endif
static xb_pack_http_slot_t g_pack_http_slots[XB_PACK_HTTP_MAX_SLOTS];
static uint32_t g_pack_http_next_gen = 1u;

static int xb_pack_stop_requested(const xb_pack_http_slot_t *slot) {
#ifdef _WIN32
    return xb_w32_atomic_load_long(&slot->stop_flag) != 0;
#else
    return atomic_load_explicit(&slot->stop_flag, memory_order_acquire) != 0;
#endif
}

static uint64_t xb_pack_monotonic_ms(void) {
#ifdef _WIN32
    return (uint64_t)GetTickCount64();
#else
    struct timespec ts;
#if defined(CLOCK_MONOTONIC)
    if (clock_gettime(CLOCK_MONOTONIC, &ts) == 0) {
        return (uint64_t)ts.tv_sec * 1000ULL + (uint64_t)(ts.tv_nsec / 1000000L);
    }
#endif
    struct timeval tv;
    if (gettimeofday(&tv, NULL) == 0) {
        return (uint64_t)tv.tv_sec * 1000ULL + (uint64_t)(tv.tv_usec / 1000L);
    }
    return 0;
#endif
}

#ifndef _WIN32
static int xb_set_fd_cloexec(int fd) {
    int flags = fcntl(fd, F_GETFD);
    if (flags < 0) {
        return -1;
    }
    return fcntl(fd, F_SETFD, flags | FD_CLOEXEC);
}

static int xb_set_fd_nonblock(int fd) {
    int flags = fcntl(fd, F_GETFL);
    if (flags < 0) {
        return -1;
    }
    return fcntl(fd, F_SETFL, flags | O_NONBLOCK);
}

static int xb_sock_prepare_nonblock(xb_sock_t fd) {
    if (xb_set_fd_cloexec(fd) != 0) {
        return -1;
    }
    return xb_set_fd_nonblock(fd);
}

static void xb_close_wake_pipe(xb_pack_http_slot_t *slot) {
    if (slot->wake_read_fd >= 0) {
        close(slot->wake_read_fd);
        slot->wake_read_fd = -1;
    }
    if (slot->wake_write_fd >= 0) {
        close(slot->wake_write_fd);
        slot->wake_write_fd = -1;
    }
}
#else
static int xb_sock_prepare_nonblock(xb_sock_t fd) {
    u_long nb = 1;
    return (ioctlsocket(fd, FIONBIO, &nb) == 0) ? 0 : -1;
}
#endif

static void xb_pack_slot_reset(xb_pack_http_slot_t *slot) {
    memset(slot, 0, sizeof(*slot));
    slot->listen_fd = XB_INVALID_SOCK;
#ifndef _WIN32
    atomic_init(&slot->stop_flag, 0);
    slot->wake_read_fd = -1;
    slot->wake_write_fd = -1;
#endif
}

static int xb_pack_parse_handle(
    uint64_t handle,
    int *out_idx,
    uint32_t *out_gen,
    uint16_t *out_port
) {
    if (handle == 0) {
        xb_hot_set_error("pack_http_stop: null handle");
        return -1;
    }
    if ((handle & XB_PACK_HTTP_HANDLE_TAG) == 0) {
        xb_hot_set_error("pack_http_stop: invalid handle tag");
        return -1;
    }
    if ((handle & XB_PACK_RESERVED_MASK) != 0) {
        xb_hot_set_error("pack_http_stop: invalid reserved handle bits");
        return -1;
    }
    uint32_t slot_id = (uint32_t)(handle & XB_PACK_SLOT_MASK);
    uint32_t gen = (uint32_t)((handle >> XB_PACK_GEN_SHIFT) & XB_PACK_GEN_MASK);
    uint16_t port = (uint16_t)((handle >> XB_PACK_PORT_SHIFT) & XB_PACK_PORT_MASK);
    if (slot_id == 0 || slot_id > XB_PACK_HTTP_MAX_SLOTS || gen == 0) {
        xb_hot_set_error("pack_http_stop: invalid slot id or generation");
        return -1;
    }
    *out_idx = (int)(slot_id - 1u);
    *out_gen = gen;
    *out_port = port;
    return 0;
}

static int xb_is_hex_char(char c) {
    return (c >= '0' && c <= '9') || (c >= 'a' && c <= 'f') || (c >= 'A' && c <= 'F');
}

static uint8_t *xb_read_file_capped(const char *path, size_t max_bytes, size_t *out_len, int *out_missing) {
    *out_len = 0;
    if (out_missing) {
        *out_missing = 0;
    }
#ifdef _WIN32
    FILE *fp = xb_w32_fopen_rb(path, out_missing);
    if (!fp) {
        return NULL;
    }
    if (_fseeki64(fp, 0, SEEK_END) != 0) {
        fclose(fp);
        return NULL;
    }
    int64_t sz = (int64_t)_ftelli64(fp);
    if (sz < 0 || (uint64_t)sz > (uint64_t)max_bytes) {
        fclose(fp);
        return NULL;
    }
    if (_fseeki64(fp, 0, SEEK_SET) != 0) {
        fclose(fp);
        return NULL;
    }
    size_t alloc_sz = (sz == 0) ? 1u : (size_t)sz;
    uint8_t *buf = (uint8_t *)malloc(alloc_sz);
    if (!buf) {
        fclose(fp);
        return NULL;
    }
    size_t total = 0;
    while (total < (size_t)sz) {
        size_t want = (size_t)sz - total;
        if (want > XB_PACK_IO_CHUNK_BYTES) {
            want = XB_PACK_IO_CHUNK_BYTES;
        }
        size_t nread = fread(buf + total, 1, want, fp);
        if (nread != want) {
            free(buf);
            fclose(fp);
            return NULL;
        }
        total += nread;
    }
    uint8_t extra = 0;
    if (fread(&extra, 1, 1, fp) != 0 || ferror(fp)) {
        free(buf);
        fclose(fp);
        return NULL;
    }
    fclose(fp);
    *out_len = total;
    return buf;
#else
    int flags = O_RDONLY;
#ifdef O_NONBLOCK
    flags |= O_NONBLOCK;
#endif
#ifdef O_CLOEXEC
    flags |= O_CLOEXEC;
#endif
    int fd = open(path, flags);
    if (fd < 0) {
        if (out_missing && errno == ENOENT) {
            *out_missing = 1;
        }
        return NULL;
    }
#ifndef O_CLOEXEC
    (void)xb_set_fd_cloexec(fd);
#endif
    struct stat st;
    if (fstat(fd, &st) != 0 || !S_ISREG(st.st_mode) || st.st_size < 0 ||
        (uint64_t)st.st_size > (uint64_t)max_bytes) {
        close(fd);
        return NULL;
    }
    size_t cap = (st.st_size > 0) ? (size_t)st.st_size : 1u;
    uint8_t *buf = (uint8_t *)malloc(cap);
    if (!buf) {
        close(fd);
        return NULL;
    }
    size_t total = 0;
    for (;;) {
        if (total > max_bytes) {
            free(buf);
            close(fd);
            return NULL;
        }
        if (total == cap) {
            if (total >= max_bytes) {
                uint8_t extra = 0;
                ssize_t en;
                do {
                    en = read(fd, &extra, 1);
                } while (en < 0 && errno == EINTR);
                if (en == 0) {
                    break;
                }
                free(buf);
                close(fd);
                return NULL;
            }
            size_t new_cap = (cap > max_bytes / 2u) ? max_bytes : (cap * 2u);
            if (new_cap <= cap) {
                free(buf);
                close(fd);
                return NULL;
            }
            uint8_t *nbuf = (uint8_t *)realloc(buf, new_cap);
            if (!nbuf) {
                free(buf);
                close(fd);
                return NULL;
            }
            buf = nbuf;
            cap = new_cap;
        }
        size_t want = cap - total;
        if (want > XB_PACK_IO_CHUNK_BYTES) {
            want = XB_PACK_IO_CHUNK_BYTES;
        }
        ssize_t n = read(fd, buf + total, want);
        if (n < 0) {
            if (errno == EINTR) {
                continue;
            }
            free(buf);
            close(fd);
            return NULL;
        }
        if (n == 0) {
            break;
        }
        total += (size_t)n;
    }
    close(fd);
    *out_len = total;
    return buf;
#endif
}

/* Returns 1 when socket is ready, 0 on deadline/idle timeout, -1 on stop/error. */
static int xb_pack_wait_sock(
    xb_pack_http_slot_t *slot,
    xb_sock_t fd,
    int for_write,
    uint64_t total_deadline_ms,
    uint64_t idle_deadline_ms
) {
    uint64_t eff_deadline = (idle_deadline_ms < total_deadline_ms)
        ? idle_deadline_ms : total_deadline_ms;
    while (!xb_pack_stop_requested(slot)) {
        uint64_t now = xb_pack_monotonic_ms();
        if (now >= eff_deadline) {
            return 0;
        }
        uint64_t rem = eff_deadline - now;
        int slice = (rem > XB_PACK_POLL_SLICE_MS) ? (int)XB_PACK_POLL_SLICE_MS : (int)rem;
#ifdef _WIN32
        WSAPOLLFD pfd;
        pfd.fd = fd;
        pfd.events = for_write ? POLLWRNORM : POLLRDNORM;
        pfd.revents = 0;
        int prc = WSAPoll(&pfd, 1, slice);
        if (prc == SOCKET_ERROR) {
            if (WSAGetLastError() == WSAEINTR) {
                continue;
            }
            return -1;
        }
        if (prc == 0) {
            continue;
        }
        if (xb_pack_stop_requested(slot)) {
            return -1;
        }
        if (for_write) {
            if (pfd.revents & (POLLERR | POLLHUP | POLLNVAL)) {
                return -1;
            }
            if (pfd.revents & POLLWRNORM) {
                return 1;
            }
        } else {
            if (pfd.revents & (POLLRDNORM | POLLIN | POLLHUP)) {
                return 1;
            }
            if (pfd.revents & (POLLERR | POLLNVAL)) {
                return -1;
            }
        }
#else
        struct pollfd pfds[2];
        nfds_t nfds = 1;
        pfds[0].fd = fd;
        pfds[0].events = for_write ? POLLOUT : POLLIN;
        pfds[0].revents = 0;
        if (slot->wake_read_fd >= 0) {
            pfds[1].fd = slot->wake_read_fd;
            pfds[1].events = POLLIN;
            pfds[1].revents = 0;
            nfds = 2;
        }
        int prc = poll(pfds, nfds, slice);
        if (prc < 0) {
            if (errno == EINTR) {
                continue;
            }
            return -1;
        }
        if (prc == 0) {
            continue;
        }
        if (xb_pack_stop_requested(slot)) {
            return -1;
        }
        if (nfds == 2 && (pfds[1].revents & (POLLIN | POLLERR | POLLHUP | POLLNVAL))) {
            return -1;
        }
        if (for_write) {
            if (pfds[0].revents & (POLLERR | POLLHUP | POLLNVAL)) {
                return -1;
            }
            if (pfds[0].revents & POLLOUT) {
                return 1;
            }
        } else {
            if (pfds[0].revents & (POLLIN | POLLHUP)) {
                return 1;
            }
            if (pfds[0].revents & (POLLERR | POLLNVAL)) {
                return -1;
            }
        }
#endif
    }
    return -1;
}

static int xb_send_all(xb_pack_http_slot_t *slot, xb_sock_t fd, const void *data, size_t len) {
    const uint8_t *p = (const uint8_t *)data;
    size_t off = 0;
    uint64_t total_deadline = xb_pack_monotonic_ms() + XB_PACK_WRITE_DEADLINE_MS;
    uint64_t idle_deadline = xb_pack_monotonic_ms() + XB_PACK_WRITE_IDLE_MS;

    while (off < len) {
        if (xb_pack_stop_requested(slot)) {
            return -1;
        }
        int w = xb_pack_wait_sock(slot, fd, 1, total_deadline, idle_deadline);
        if (w <= 0) {
            return -1;
        }
        size_t rem = len - off;
        size_t chunk = (rem > XB_PACK_IO_CHUNK_BYTES) ? XB_PACK_IO_CHUNK_BYTES : rem;
#ifdef _WIN32
        int n = send(fd, (const char *)(p + off), (int)chunk, 0);
        if (n == SOCKET_ERROR) {
            int err = WSAGetLastError();
            if (err == WSAEINTR || err == WSAEWOULDBLOCK) {
                continue;
            }
            return -1;
        }
        if (n == 0) {
            return -1;
        }
        off += (size_t)n;
#else
        ssize_t n = send(fd, p + off, chunk, XB_SEND_FLAGS);
        if (n < 0) {
            if (errno == EINTR || errno == EAGAIN || errno == EWOULDBLOCK) {
                continue;
            }
            return -1;
        }
        if (n == 0) {
            return -1;
        }
        off += (size_t)n;
#endif
        idle_deadline = xb_pack_monotonic_ms() + XB_PACK_WRITE_IDLE_MS;
    }
    return 0;
}

static void xb_pack_drain_client(xb_pack_http_slot_t *slot, xb_sock_t cfd) {
    if (xb_pack_stop_requested(slot)) {
        return;
    }
    (void)xb_shutdown_wr(cfd);
    uint64_t deadline = xb_pack_monotonic_ms() + XB_PACK_DRAIN_DEADLINE_MS;
    size_t drained = 0;
    uint8_t sink[512];

    while (drained < XB_PACK_DRAIN_MAX_BYTES && !xb_pack_stop_requested(slot)) {
        int w = xb_pack_wait_sock(slot, cfd, 0, deadline, deadline);
        if (w <= 0) {
            break;
        }
        size_t rem = XB_PACK_DRAIN_MAX_BYTES - drained;
        size_t want = (rem > sizeof(sink)) ? sizeof(sink) : rem;
#ifdef _WIN32
        int n = recv(cfd, (char *)sink, (int)want, 0);
        if (n == SOCKET_ERROR) {
            int err = WSAGetLastError();
            if (err == WSAEINTR || err == WSAEWOULDBLOCK) {
                continue;
            }
            break;
        }
#else
        ssize_t n = recv(cfd, sink, want, 0);
        if (n < 0) {
            if (errno == EINTR || errno == EAGAIN || errno == EWOULDBLOCK) {
                continue;
            }
            break;
        }
#endif
        if (n == 0) {
            break;
        }
        drained += (size_t)n;
    }
}

static int xb_send_text_resp(
    xb_pack_http_slot_t *slot,
    xb_sock_t fd,
    const char *status,
    const char *ctype,
    const char *body
) {
    size_t blen = strlen(body);
    char hdr[384];
    int hlen = snprintf(
        hdr, sizeof(hdr),
        "HTTP/1.1 %s\r\nContent-Type: %s\r\nContent-Length: %llu\r\nConnection: close\r\n\r\n",
        status, ctype, (unsigned long long)blen);
    if (hlen <= 0 || (size_t)hlen >= sizeof(hdr)) {
        return -1;
    }
    if (xb_send_all(slot, fd, hdr, (size_t)hlen) != 0) {
        return -1;
    }
    if (blen > 0 && xb_send_all(slot, fd, body, blen) != 0) {
        return -1;
    }
    return 0;
}

static int xb_send_bytes_resp(
    xb_pack_http_slot_t *slot,
    xb_sock_t fd,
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
            "HTTP/1.1 200 OK\r\nContent-Type: %s\r\nETag: \"%s\"\r\nContent-Length: %llu\r\nConnection: close\r\n\r\n",
            ctype, etag_opt, (unsigned long long)blen);
    } else {
        hlen = snprintf(
            hdr, sizeof(hdr),
            "HTTP/1.1 200 OK\r\nContent-Type: %s\r\nContent-Length: %llu\r\nConnection: close\r\n\r\n",
            ctype, (unsigned long long)blen);
    }
    if (hlen <= 0 || (size_t)hlen >= sizeof(hdr)) {
        return -1;
    }
    if (xb_send_all(slot, fd, hdr, (size_t)hlen) != 0) {
        return -1;
    }
    if (blen > 0 && xb_send_all(slot, fd, body, blen) != 0) {
        return -1;
    }
    return 0;
}

static void xb_pack_http_handle_client(xb_pack_http_slot_t *slot, xb_sock_t cfd) {
    if (xb_sock_prepare_nonblock(cfd) != 0) {
        return;
    }
#ifdef SO_NOSIGPIPE
    {
        int nosig = 1;
        (void)setsockopt(cfd, SOL_SOCKET, SO_NOSIGPIPE, &nosig, sizeof(nosig));
    }
#endif

    char req[XB_PACK_REQ_MAX_BYTES + 1];
    size_t got = 0;
    int header_complete = 0;
    uint64_t read_deadline = xb_pack_monotonic_ms() + XB_PACK_READ_DEADLINE_MS;

    while (got < XB_PACK_REQ_MAX_BYTES) {
        if (xb_pack_stop_requested(slot)) {
            return;
        }
        int w = xb_pack_wait_sock(slot, cfd, 0, read_deadline, read_deadline);
        if (w <= 0) {
            return;
        }
#ifdef _WIN32
        int n = recv(cfd, req + got, (int)(XB_PACK_REQ_MAX_BYTES - got), 0);
        if (n == SOCKET_ERROR) {
            int err = WSAGetLastError();
            if (err == WSAEINTR || err == WSAEWOULDBLOCK) {
                continue;
            }
            return;
        }
#else
        ssize_t n = recv(cfd, req + got, XB_PACK_REQ_MAX_BYTES - got, 0);
        if (n < 0) {
            if (errno == EINTR || errno == EAGAIN || errno == EWOULDBLOCK) {
                continue;
            }
            return;
        }
#endif
        if (n == 0) {
            break;
        }
        if (memchr(req + got, '\0', (size_t)n) != NULL) {
            if (xb_send_text_resp(slot, cfd, "400 Bad Request", "text/plain", "bad request\n") == 0) {
                xb_pack_drain_client(slot, cfd);
            }
            return;
        }
        got += (size_t)n;
        req[got] = '\0';
        if (strstr(req, "\r\n\r\n") != NULL || strstr(req, "\n\n") != NULL) {
            header_complete = 1;
            break;
        }
    }
    if (got == 0) {
        return;
    }
    if (!header_complete) {
        if (got >= XB_PACK_REQ_MAX_BYTES) {
            if (xb_send_text_resp(
                    slot,
                    cfd,
                    "431 Request Header Fields Too Large",
                    "text/plain",
                    "request headers too large\n") == 0) {
                xb_pack_drain_client(slot, cfd);
            }
        } else {
            if (xb_send_text_resp(
                    slot,
                    cfd,
                    "400 Bad Request",
                    "text/plain",
                    "bad request\n") == 0) {
                xb_pack_drain_client(slot, cfd);
            }
        }
        return;
    }
    req[got] = '\0';

    char *line_end = strpbrk(req, "\r\n");
    if (!line_end || line_end == req) {
        if (xb_send_text_resp(slot, cfd, "400 Bad Request", "text/plain", "bad request\n") == 0) {
            xb_pack_drain_client(slot, cfd);
        }
        return;
    }
    *line_end = '\0';

    char method[16];
    char target[512];
    method[0] = '\0';
    target[0] = '\0';
    if (sscanf(req, "%15s %511s", method, target) != 2) {
        if (xb_send_text_resp(slot, cfd, "400 Bad Request", "text/plain", "bad request\n") == 0) {
            xb_pack_drain_client(slot, cfd);
        }
        return;
    }
    char *q = strchr(target, '?');
    if (q) {
        *q = '\0';
    }

    int sent_ok;
    if (strcmp(method, "GET") != 0) {
        sent_ok = xb_send_text_resp(slot, cfd, "405 Method Not Allowed", "text/plain", "method not allowed\n");
    } else if (strcmp(target, "/pack.zip") == 0 ||
               (slot->sha1_path[0] != '\0' && strcmp(target, slot->sha1_path) == 0)) {
        sent_ok = xb_send_bytes_resp(slot, cfd, "application/zip", slot->sha1_hex, slot->pack_bytes, slot->pack_len);
    } else if (strcmp(target, "/bedrock-manifest.json") == 0) {
        if (slot->manifest_bytes && slot->manifest_len > 0) {
            sent_ok = xb_send_bytes_resp(slot, cfd, "application/json", NULL, slot->manifest_bytes, slot->manifest_len);
        } else {
            sent_ok = xb_send_text_resp(slot, cfd, "404 Not Found", "text/plain", "not found\n");
        }
    } else if (strcmp(target, "/healthz") == 0) {
        sent_ok = xb_send_text_resp(slot, cfd, "200 OK", "text/plain", "ok\n");
    } else {
        sent_ok = xb_send_text_resp(slot, cfd, "404 Not Found", "text/plain", "not found\n");
    }
    if (sent_ok == 0) {
        xb_pack_drain_client(slot, cfd);
    }
}

#ifdef _WIN32
static DWORD WINAPI xb_pack_http_thread(LPVOID arg) {
    xb_pack_http_slot_t *slot = (xb_pack_http_slot_t *)arg;
    WSAPOLLFD pfd;
    pfd.fd = slot->listen_fd;
    pfd.events = POLLRDNORM;

    while (!xb_pack_stop_requested(slot)) {
        pfd.revents = 0;
        int prc = WSAPoll(&pfd, 1, (int)XB_PACK_POLL_SLICE_MS);
        if (prc == SOCKET_ERROR) {
            if (WSAGetLastError() == WSAEINTR) {
                continue;
            }
            break;
        }
        if (prc == 0) {
            continue;
        }
        if (xb_pack_stop_requested(slot)) {
            break;
        }
        if (pfd.revents & (POLLERR | POLLNVAL)) {
            break;
        }
        if (pfd.revents & (POLLRDNORM | POLLIN)) {
            struct sockaddr_in caddr;
            int clen = (int)sizeof(caddr);
            xb_sock_t cfd = accept(slot->listen_fd, (struct sockaddr *)&caddr, &clen);
            if (cfd == XB_INVALID_SOCK) {
                int err = WSAGetLastError();
                if (err == WSAEINTR || err == WSAEWOULDBLOCK) {
                    continue;
                }
                continue;
            }
            xb_pack_http_handle_client(slot, cfd);
            xb_close_sock(cfd);
        }
    }
    return 0;
}
#else
static void *xb_pack_http_thread(void *arg) {
    xb_pack_http_slot_t *slot = (xb_pack_http_slot_t *)arg;
    struct pollfd pfds[2];
    pfds[0].fd = slot->listen_fd;
    pfds[0].events = POLLIN;
    pfds[1].fd = slot->wake_read_fd;
    pfds[1].events = POLLIN;

    while (!xb_pack_stop_requested(slot)) {
        pfds[0].revents = 0;
        pfds[1].revents = 0;
        int prc = poll(pfds, 2, (int)XB_PACK_POLL_SLICE_MS);
        if (prc < 0) {
            if (errno == EINTR) {
                continue;
            }
            break;
        }
        if (prc == 0) {
            continue;
        }
        if (xb_pack_stop_requested(slot) ||
            (pfds[1].revents & (POLLIN | POLLERR | POLLHUP | POLLNVAL))) {
            break;
        }
        if (pfds[0].revents & (POLLERR | POLLNVAL)) {
            break;
        }
        if (pfds[0].revents & POLLIN) {
            struct sockaddr_in caddr;
            socklen_t clen = sizeof(caddr);
            xb_sock_t cfd = accept(slot->listen_fd, (struct sockaddr *)&caddr, &clen);
            if (cfd == XB_INVALID_SOCK) {
                if (errno == EINTR || errno == EAGAIN || errno == EWOULDBLOCK) {
                    continue;
                }
                continue;
            }
            xb_pack_http_handle_client(slot, cfd);
            xb_close_sock(cfd);
        }
    }

    xb_pack_lock();
    slot->thread_exited = 1;
    pthread_cond_broadcast(&g_pack_http_cv);
    xb_pack_unlock();
    return NULL;
}
#endif

uint64_t xb_hot_pack_http_start(const char *pack_dir, const char *sha1_hex, uint16_t port) {
    xb_hot_clear_error();
    if (!pack_dir || pack_dir[0] == '\0') {
        xb_hot_set_error("pack_http_start: empty pack_dir");
        return 0;
    }

#ifdef _WIN32
    if (xb_w32_ensure_winsock(g_xb_hot_last_error, sizeof(g_xb_hot_last_error)) != 0) {
        return 0;
    }
#endif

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

    xb_sock_t lfd = socket(AF_INET, SOCK_STREAM, 0);
    if (lfd == XB_INVALID_SOCK) {
        free(pack_bytes);
        free(manifest_bytes);
        xb_hot_set_error("pack_http_start: socket() failed");
        return 0;
    }
    if (xb_sock_prepare_nonblock(lfd) != 0) {
        xb_close_sock(lfd);
        free(pack_bytes);
        free(manifest_bytes);
        xb_hot_set_error("pack_http_start: failed to configure listening socket");
        return 0;
    }

#ifdef _WIN32
    BOOL reuse = TRUE;
    (void)setsockopt(lfd, SOL_SOCKET, SO_REUSEADDR, (const char *)&reuse, sizeof(reuse));
#else
    int reuse = 1;
    (void)setsockopt(lfd, SOL_SOCKET, SO_REUSEADDR, &reuse, sizeof(reuse));
#endif

    struct sockaddr_in addr;
    memset(&addr, 0, sizeof(addr));
    addr.sin_family = AF_INET;
    addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    addr.sin_port = htons(port);

    if (bind(lfd, (struct sockaddr *)&addr, sizeof(addr)) != 0) {
        xb_close_sock(lfd);
        free(pack_bytes);
        free(manifest_bytes);
        xb_hot_set_error("pack_http_start: bind() failed");
        return 0;
    }
    if (listen(lfd, 16) != 0) {
        xb_close_sock(lfd);
        free(pack_bytes);
        free(manifest_bytes);
        xb_hot_set_error("pack_http_start: listen() failed");
        return 0;
    }

    socklen_t alen = (socklen_t)sizeof(addr);
    if (getsockname(lfd, (struct sockaddr *)&addr, &alen) != 0) {
        xb_close_sock(lfd);
        free(pack_bytes);
        free(manifest_bytes);
        xb_hot_set_error("pack_http_start: getsockname() failed");
        return 0;
    }
    uint16_t actual_port = ntohs(addr.sin_port);

#ifndef _WIN32
    int wake_fds[2] = { -1, -1 };
    if (pipe(wake_fds) != 0 ||
        xb_sock_prepare_nonblock(wake_fds[0]) != 0 ||
        xb_sock_prepare_nonblock(wake_fds[1]) != 0) {
        if (wake_fds[0] >= 0) close(wake_fds[0]);
        if (wake_fds[1] >= 0) close(wake_fds[1]);
        xb_close_sock(lfd);
        free(pack_bytes);
        free(manifest_bytes);
        xb_hot_set_error("pack_http_start: pipe() failed");
        return 0;
    }
#endif

    xb_pack_lock();
    int found = -1;
    for (int i = 0; i < XB_PACK_HTTP_MAX_SLOTS; i++) {
        if (!g_pack_http_slots[i].active) {
            found = i;
            break;
        }
    }
    if (found < 0) {
        xb_pack_unlock();
#ifndef _WIN32
        close(wake_fds[0]);
        close(wake_fds[1]);
#endif
        xb_close_sock(lfd);
        free(pack_bytes);
        free(manifest_bytes);
        xb_hot_set_error("pack_http_start: no free server slots");
        return 0;
    }

    /* Fail closed on exhausted generation space without wrapping back to 1. */
    if (g_pack_http_next_gen == 0u || g_pack_http_next_gen > (uint32_t)XB_PACK_GEN_MASK) {
        xb_pack_unlock();
#ifndef _WIN32
        close(wake_fds[0]);
        close(wake_fds[1]);
#endif
        xb_close_sock(lfd);
        free(pack_bytes);
        free(manifest_bytes);
        xb_hot_set_error("pack_http_start: handle generation space exhausted");
        return 0;
    }

    uint32_t gen = g_pack_http_next_gen;

    xb_pack_http_slot_t *slot = &g_pack_http_slots[found];
    xb_pack_slot_reset(slot);
    slot->active = 1;
    slot->stopping = 0;
    slot->shutdown_timed_out = 0;
#ifdef _WIN32
    slot->stop_flag = 0;
#else
    atomic_init(&slot->stop_flag, 0);
#endif
    slot->listen_fd = lfd;
    slot->port = actual_port;
    slot->generation = gen;
    slot->pack_bytes = pack_bytes;
    slot->pack_len = pack_len;
    slot->manifest_bytes = manifest_bytes;
    slot->manifest_len = manifest_len;
#ifndef _WIN32
    slot->thread_exited = 0;
    slot->wake_read_fd = wake_fds[0];
    slot->wake_write_fd = wake_fds[1];
#endif
    memcpy(slot->sha1_hex, clean_sha1, sizeof(clean_sha1));
    if (clean_sha1[0] != '\0') {
        snprintf(slot->sha1_path, sizeof(slot->sha1_path), "/pack/%s.zip", clean_sha1);
    }
    uint32_t slot_id = (uint32_t)(found + 1);
    uint64_t handle = XB_PACK_HTTP_HANDLE_TAG |
        ((uint64_t)actual_port << XB_PACK_PORT_SHIFT) |
        ((uint64_t)gen << XB_PACK_GEN_SHIFT) |
        (uint64_t)slot_id;
    slot->handle = handle;

#ifdef _WIN32
    slot->thread = CreateThread(NULL, 0, xb_pack_http_thread, slot, 0, NULL);
    if (slot->thread == NULL) {
        xb_close_sock(lfd);
        free(pack_bytes);
        free(manifest_bytes);
        xb_pack_slot_reset(slot);
        xb_pack_unlock();
        xb_hot_set_error("pack_http_start: CreateThread() failed");
        return 0;
    }
#else
    int rc = pthread_create(&slot->thread, NULL, xb_pack_http_thread, slot);
    if (rc != 0) {
        xb_close_wake_pipe(slot);
        xb_close_sock(lfd);
        free(pack_bytes);
        free(manifest_bytes);
        xb_pack_slot_reset(slot);
        xb_pack_unlock();
        xb_hot_set_error("pack_http_start: pthread_create() failed");
        return 0;
    }
#endif
    g_pack_http_next_gen = gen + 1u;
    xb_pack_unlock();
    return handle;
}

int32_t xb_hot_pack_http_stop(uint64_t handle) {
    xb_hot_clear_error();
    int idx = 0;
    uint32_t gen = 0;
    uint16_t port = 0;
    if (xb_pack_parse_handle(handle, &idx, &gen, &port) != 0) {
        return -1;
    }

    xb_pack_lock();
    xb_pack_http_slot_t *slot = &g_pack_http_slots[idx];
    if (!slot->active || slot->stopping || slot->generation != gen ||
        slot->port != port || slot->handle != handle) {
        xb_pack_unlock();
        xb_hot_set_error("pack_http_stop: handle not active");
        return -1;
    }
    slot->stopping = 1;
#ifdef _WIN32
    xb_w32_atomic_store_long(&slot->stop_flag, 1);
    HANDLE tid = slot->thread;
    xb_pack_unlock();

    DWORD wrc = WaitForSingleObject(tid, XB_PACK_SHUTDOWN_DEADLINE_MS);
    if (wrc != WAIT_OBJECT_0) {
        /* Keep slot resources intact while the worker thread may still run. */
        xb_pack_lock();
        slot->shutdown_timed_out = 1;
        xb_pack_unlock();
        xb_hot_set_error("pack_http_stop: shutdown deadline exceeded");
        return -1;
    }
    (void)CloseHandle(tid);
#else
    atomic_store_explicit(&slot->stop_flag, 1, memory_order_release);
    if (slot->wake_write_fd >= 0) {
        char byte = 1;
        ssize_t wn;
        do {
            wn = write(slot->wake_write_fd, &byte, 1);
        } while (wn < 0 && errno == EINTR);
        (void)wn;
    }

    uint64_t mono_deadline = xb_pack_monotonic_ms() + XB_PACK_SHUTDOWN_DEADLINE_MS;
    while (!slot->thread_exited) {
        uint64_t now_mono = xb_pack_monotonic_ms();
        if (now_mono >= mono_deadline) {
            break;
        }
        uint64_t rem_ms = mono_deadline - now_mono;
        /* Cap wait slices to 1s so CLOCK_REALTIME jumps cannot extend past mono_deadline. */
        uint64_t wait_ms = (rem_ms > 1000u) ? 1000u : rem_ms;
        struct timespec ts;
        if (clock_gettime(CLOCK_REALTIME, &ts) != 0) {
            struct timeval tv;
            gettimeofday(&tv, NULL);
            ts.tv_sec = tv.tv_sec;
            ts.tv_nsec = (long)tv.tv_usec * 1000L;
        }
        ts.tv_sec += (time_t)(wait_ms / 1000u);
        ts.tv_nsec += (long)((wait_ms % 1000u) * 1000000u);
        if (ts.tv_nsec >= 1000000000L) {
            ts.tv_sec += 1;
            ts.tv_nsec -= 1000000000L;
        }
        int wrc = pthread_cond_timedwait(&g_pack_http_cv, &g_pack_http_mu, &ts);
        if (wrc != 0 && wrc != ETIMEDOUT && wrc != EINTR) {
            break;
        }
    }
    if (!slot->thread_exited) {
        /* Keep slot resources intact while the worker thread may still run. */
        slot->shutdown_timed_out = 1;
        xb_pack_unlock();
        xb_hot_set_error("pack_http_stop: shutdown deadline exceeded");
        return -1;
    }
    pthread_t tid = slot->thread;
    xb_pack_unlock();

    (void)pthread_join(tid, NULL);
#endif

    xb_pack_lock();
#ifndef _WIN32
    xb_close_wake_pipe(slot);
#endif
    if (slot->listen_fd != XB_INVALID_SOCK) {
        xb_close_sock(slot->listen_fd);
    }
    free(slot->pack_bytes);
    free(slot->manifest_bytes);
    xb_pack_slot_reset(slot);
    xb_pack_unlock();
    return 0;
}
