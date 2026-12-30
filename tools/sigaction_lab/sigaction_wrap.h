/* SPDX-License-Identifier: MIT */
#ifndef XB_SIGACTION_LAB_WRAP_H
#define XB_SIGACTION_LAB_WRAP_H

#include <signal.h>
#include <stdint.h>

#define LAB_TRAP_SIG_COUNT 5u

/* Platform/architecture-guarded SA_RESTORER normalization bit.
 * Prefer the public <signal.h> macro when exported. On Linux x86_64/i386
 * glibc, <signal.h> omits SA_RESTORER while kernel UAPI <asm/signal.h>
 * defines SA_RESTORER as 0x04000000 (verified in
 * /usr/include/x86_64-linux-gnu/asm/signal.h:62) and glibc sets it on
 * sigaction() installs. Never mask unrelated flags or unverified
 * platforms/architectures. */
#if defined(SA_RESTORER)
#define LAB_SA_RESTORER_BIT ((unsigned int)SA_RESTORER)
#define LAB_HAS_SA_RESTORER_BIT 1
#elif defined(__linux__) && (defined(__x86_64__) || defined(__i386__))
#define LAB_SA_RESTORER_BIT 0x04000000u
#define LAB_HAS_SA_RESTORER_BIT 1
#else
#define LAB_SA_RESTORER_BIT 0u
#define LAB_HAS_SA_RESTORER_BIT 0
#endif

/* Verified in /usr/include/x86_64-linux-gnu/bits/sigaction.h:52. */
#if defined(__linux__) && defined(__GLIBC__) && (defined(__x86_64__) || defined(__i386__))
#define LAB_HAS_GLIBC_SA_RESTORER_FIELD 1
#else
#define LAB_HAS_GLIBC_SA_RESTORER_FIELD 0
#endif

typedef struct lab_sa_stats {
    uint64_t total;
    uint64_t query;
    uint64_t mutate;
    uint64_t mutate_trap;
    uint64_t mutate_ext;
    uint64_t mutate_dfl;
    uint64_t mutate_ign;
    uint64_t mutate_other;
    uint64_t non_trap_total;
    uint64_t per_sig_query[LAB_TRAP_SIG_COUNT];
    uint64_t per_sig_mutate[LAB_TRAP_SIG_COUNT];
    uint64_t restorer_on_act;
    uint64_t restorer_on_oldact;
    uint64_t restorer_only_on_oldact;
    uint64_t restorer_ptr_nonzero_oldact;
    uint64_t redundant_same_handler;
    uint64_t redundant_flags_only_restorer;
    unsigned int sa_restorer_mask;
    int has_sa_restorer_macro;
} lab_sa_stats_t;

int lab_raw_sigaction(int signum, const struct sigaction *act, struct sigaction *oldact);
int lab_trap_sig_index(int signum);
int lab_trap_sig_at(unsigned int idx);

void lab_wrap_reset_ext_handlers(void);
int lab_wrap_register_ext_handler(uintptr_t fn_addr);

uintptr_t lab_fn_to_uptr_plain(void (*fn)(int));
uintptr_t lab_fn_to_uptr_siginfo(void (*fn)(int, siginfo_t *, void *));

void lab_sa_stats_capture(lab_sa_stats_t *out);
void lab_sa_stats_diff(
    const lab_sa_stats_t *after,
    const lab_sa_stats_t *before,
    lab_sa_stats_t *delta
);

#endif /* XB_SIGACTION_LAB_WRAP_H */
