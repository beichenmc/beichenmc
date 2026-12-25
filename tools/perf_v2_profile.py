#!/usr/bin/env python3
"""XBeichen Perf v2 profiler driver (stdlib Python + embedded C sampler).

Used when `perf` / Blood's `libprof.so` are unavailable in WSL2. Builds a small
async-signal-safe `LD_PRELOAD` shared library in `/tmp/xb_prof_sampler.so` that:
  1. Samples active CPU stacks across all threads via `ITIMER_PROF` / `SIGPROF`
     using safe frame-pointer unwinding constrained by `/proc/self/maps`.
  2. Tracks exact `malloc`/`calloc`/`realloc`/`free` allocation sites and live
     bytes at exit via a reentrancy-guarded open-addressed table.
  3. Writes raw stack samples + alloc stats at exit (no `malloc`/`dladdr` inside
     signal handlers).

This script then resolves addresses against the target binary's symbol table
(`nm -n` + `dl_maps` base offset for PIE binaries), emits standard folded
flamegraph stacks (`--folded PATH`), and prints:
  - Top self-CPU functions
  - Top inclusive-CPU functions
  - Top allocation sites (count + total bytes)
  - Top live-at-exit heap sites (live count + live bytes)
"""

from __future__ import annotations

import argparse
import bisect
from collections import Counter, defaultdict
import os
import re
import subprocess
import sys
import tempfile
from typing import Any, Optional

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
if SCRIPT_DIR not in sys.path:
    sys.path.insert(0, SCRIPT_DIR)

import perf_v2_bench as bench  # noqa: E402

SAMPLER_SO = "/tmp/xb_prof_sampler.so"
SAMPLER_C = "/tmp/xb_prof_sampler.c"

SAMPLER_SOURCE = r'''
#define _GNU_SOURCE
#include <dlfcn.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/time.h>
#include <ucontext.h>
#include <unistd.h>
#include <unwind.h>

#define MAX_DEPTH 32
#define MAX_SAMPLES 262144
#define MAX_MAPS 128
#define ALLOC_SLOTS 32768
#define PTR_SLOTS 262144
#define ALLOC_FRAMES 10

typedef struct {
    uintptr_t start;
    uintptr_t end;
    uintptr_t offset;
    int exec;
    int writable;
    int is_main;
} MapEntry;

typedef struct {
    uint32_t depth;
    uintptr_t pcs[MAX_DEPTH];
} Sample;

typedef struct {
    uintptr_t frames[ALLOC_FRAMES];
    uint64_t count;
    uint64_t bytes;
    int64_t live_count;
    int64_t live_bytes;
} AllocSlot;

typedef struct {
    uintptr_t ptr;
    uint64_t size;
    uint32_t slot_idx;
} PtrSlot;

static MapEntry g_maps[MAX_MAPS];
static int g_num_maps = 0;
static uintptr_t g_main_base = 0;

static Sample g_samples[MAX_SAMPLES];
static volatile uint64_t g_sample_idx = 0;
static volatile int g_sampling_active = 0;
static volatile int g_dumped = 0;

static AllocSlot g_alloc_slots[ALLOC_SLOTS];
static PtrSlot g_ptr_slots[PTR_SLOTS];
static pthread_mutex_t g_alloc_lock = PTHREAD_MUTEX_INITIALIZER;
static __thread int t_in_hook = 0;
static int g_track_alloc = 0;
static int g_alloc_ready = 0;

static void *(*real_malloc)(size_t) = NULL;
static void *(*real_calloc)(size_t, size_t) = NULL;
static void *(*real_realloc)(void *, size_t) = NULL;
static void (*real_free)(void *) = NULL;
static uint8_t g_bootstrap_buf[131072];
static size_t g_bootstrap_off = 0;

static char g_out_raw[512];
static char g_out_alloc[512];
static char g_out_maps[512];

static void load_maps(void) {
    FILE *f = fopen("/proc/self/maps", "r");
    if (!f) return;
    char self_path[512];
    ssize_t sl = readlink("/proc/self/exe", self_path, sizeof(self_path) - 1);
    if (sl > 0) self_path[sl] = '\0';
    else self_path[0] = '\0';

    char line[1024];
    while (fgets(line, sizeof(line), f) && g_num_maps < MAX_MAPS) {
        unsigned long long s = 0, e = 0, off = 0;
        char perms[8] = {0};
        char path[512] = {0};
        int n = sscanf(line, "%llx-%llx %7s %llx %*s %*s %511[^\n]", &s, &e, perms, &off, path);
        if (n < 4) continue;
        MapEntry *m = &g_maps[g_num_maps++];
        m->start = (uintptr_t)s;
        m->end = (uintptr_t)e;
        m->offset = (uintptr_t)off;
        m->exec = (perms[2] == 'x');
        m->writable = (perms[1] == 'w');
        m->is_main = (n >= 5 && self_path[0] && strstr(path, self_path) != NULL);
        if (m->is_main && g_main_base == 0 && off == 0) {
            g_main_base = m->start;
        }
        if (m->is_main && m->exec && g_main_base == 0) {
            g_main_base = m->start - m->offset;
        }
    }
    fclose(f);
}

static inline int is_exec_addr(uintptr_t p) {
    for (int i = 0; i < g_num_maps; i++) {
        if (g_maps[i].exec && p >= g_maps[i].start && p < g_maps[i].end) return 1;
    }
    return 0;
}

static inline int is_stack_readable(uintptr_t p) {
    if (p < 0x10000 || (p & 7) != 0) return 0;
    for (int i = 0; i < g_num_maps; i++) {
        if (g_maps[i].writable && p >= g_maps[i].start && (p + 16) <= g_maps[i].end) return 1;
    }
    return 0;
}

static void sigprof_handler(int sig, siginfo_t *info, void *uctx) {
    (void)sig;
    (void)info;
    if (!g_sampling_active) return;
    uint64_t idx = __atomic_fetch_add(&g_sample_idx, 1, __ATOMIC_RELAXED);
    if (idx >= MAX_SAMPLES) return;

    ucontext_t *uc = (ucontext_t *)uctx;
    uintptr_t rip = (uintptr_t)uc->uc_mcontext.gregs[REG_RIP];
    uintptr_t rbp = (uintptr_t)uc->uc_mcontext.gregs[REG_RBP];

    Sample *sp = &g_samples[idx];
    uint32_t d = 0;
    if (rip) sp->pcs[d++] = rip;

    while (d < MAX_DEPTH && rbp && is_stack_readable(rbp)) {
        uintptr_t *fp = (uintptr_t *)rbp;
        uintptr_t next_rbp = fp[0];
        uintptr_t ret = fp[1];
        if (!ret || !is_exec_addr(ret)) break;
        sp->pcs[d++] = ret;
        if (next_rbp <= rbp || (next_rbp - rbp) > (8u << 20)) break;
        rbp = next_rbp;
    }
    sp->depth = d;
}

static void init_alloc_syms(void) {
    if (g_alloc_ready) return;
    real_malloc = (void *(*)(size_t))dlsym(RTLD_NEXT, "malloc");
    real_calloc = (void *(*)(size_t, size_t))dlsym(RTLD_NEXT, "calloc");
    real_realloc = (void *(*)(void *, size_t))dlsym(RTLD_NEXT, "realloc");
    real_free = (void (*)(void *))dlsym(RTLD_NEXT, "free");
    if (real_malloc && real_calloc && real_realloc && real_free) {
        g_alloc_ready = 1;
    }
}

static inline uint32_t hash_u64(uintptr_t x) {
    x ^= x >> 33;
    x *= 0xff51afd7ed558ccdULL;
    x ^= x >> 33;
    x *= 0xc4ceb9fe1a85ec53ULL;
    x ^= x >> 33;
    return (uint32_t)x;
}

typedef struct {
    uintptr_t frames[ALLOC_FRAMES];
    int n;
    int skip;
} UnwindCtx;

static inline int is_main_exec_addr(uintptr_t p) {
    for (int i = 0; i < g_num_maps; i++) {
        if (g_maps[i].exec && g_maps[i].is_main && p >= g_maps[i].start && p < g_maps[i].end) return 1;
    }
    return 0;
}

static _Unwind_Reason_Code alloc_unwind_cb(struct _Unwind_Context *ctx, void *arg) {
    UnwindCtx *uc = (UnwindCtx *)arg;
    uintptr_t ip = (uintptr_t)_Unwind_GetIP(ctx);
    if (!ip) return _URC_END_OF_STACK;
    if (uc->skip > 0) {
        uc->skip--;
        return _URC_NO_REASON;
    }
    if (!is_main_exec_addr(ip)) {
        if (uc->n == 0) return _URC_NO_REASON;
        return _URC_NO_REASON;
    }
    uc->frames[uc->n++] = ip;
    if (uc->n >= ALLOC_FRAMES) return _URC_END_OF_STACK;
    return _URC_NO_REASON;
}

static inline void capture_alloc_frames(uintptr_t frames[ALLOC_FRAMES], uintptr_t ret0) {
    memset(frames, 0, sizeof(uintptr_t) * ALLOC_FRAMES);
    UnwindCtx uc;
    memset(&uc, 0, sizeof(uc));
    uc.skip = 1;
    _Unwind_Backtrace(alloc_unwind_cb, &uc);
    if (uc.n > 0) {
        memcpy(frames, uc.frames, sizeof(uintptr_t) * ALLOC_FRAMES);
    } else {
        frames[0] = ret0;
    }
}

static void record_alloc(void *ptr, size_t sz, const uintptr_t frames[ALLOC_FRAMES]) {
    if (!g_track_alloc || !ptr) return;
    pthread_mutex_lock(&g_alloc_lock);
    uintptr_t hv = 0;
    for (int f = 0; f < ALLOC_FRAMES; f++) {
        hv ^= frames[f] * (0x9e3779b97f4a7c15ULL + (uintptr_t)f * 0xbf58476d1ce4e5b9ULL);
        hv = (hv << 13) | (hv >> 51);
    }
    uint32_t h = hash_u64(hv) & (ALLOC_SLOTS - 1);
    uint32_t slot_idx = ALLOC_SLOTS;
    for (uint32_t probe = 0; probe < 64; probe++) {
        uint32_t i = (h + probe) & (ALLOC_SLOTS - 1);
        int empty = (g_alloc_slots[i].frames[0] == 0);
        int match = (!empty && memcmp(g_alloc_slots[i].frames, frames, sizeof(uintptr_t) * ALLOC_FRAMES) == 0);
        if (empty || match) {
            if (empty) {
                memcpy(g_alloc_slots[i].frames, frames, sizeof(uintptr_t) * ALLOC_FRAMES);
            }
            g_alloc_slots[i].count++;
            g_alloc_slots[i].bytes += (uint64_t)sz;
            g_alloc_slots[i].live_count++;
            g_alloc_slots[i].live_bytes += (int64_t)sz;
            slot_idx = i;
            break;
        }
    }
    if (slot_idx < ALLOC_SLOTS) {
        uint32_t ph = hash_u64((uintptr_t)ptr) & (PTR_SLOTS - 1);
        for (uint32_t probe = 0; probe < 16; probe++) {
            uint32_t i = (ph + probe) & (PTR_SLOTS - 1);
            if (g_ptr_slots[i].ptr == 0 || g_ptr_slots[i].ptr == (uintptr_t)ptr) {
                g_ptr_slots[i].ptr = (uintptr_t)ptr;
                g_ptr_slots[i].size = (uint64_t)sz;
                g_ptr_slots[i].slot_idx = slot_idx;
                break;
            }
        }
    }
    pthread_mutex_unlock(&g_alloc_lock);
}

static void record_free(void *ptr) {
    if (!g_track_alloc || !ptr) return;
    pthread_mutex_lock(&g_alloc_lock);
    uint32_t ph = hash_u64((uintptr_t)ptr) & (PTR_SLOTS - 1);
    for (uint32_t probe = 0; probe < 16; probe++) {
        uint32_t i = (ph + probe) & (PTR_SLOTS - 1);
        if (g_ptr_slots[i].ptr == (uintptr_t)ptr) {
            uint32_t s = g_ptr_slots[i].slot_idx;
            if (s < ALLOC_SLOTS) {
                g_alloc_slots[s].live_count--;
                g_alloc_slots[s].live_bytes -= (int64_t)g_ptr_slots[i].size;
            }
            g_ptr_slots[i].ptr = 0;
            g_ptr_slots[i].size = 0;
            break;
        }
    }
    pthread_mutex_unlock(&g_alloc_lock);
}

void *malloc(size_t sz) {
    if (!g_alloc_ready) {
        if (t_in_hook) {
            size_t a = (sz + 15) & ~((size_t)15);
            if (g_bootstrap_off + a <= sizeof(g_bootstrap_buf)) {
                void *p = &g_bootstrap_buf[g_bootstrap_off];
                g_bootstrap_off += a;
                return p;
            }
            return NULL;
        }
        t_in_hook = 1;
        init_alloc_syms();
        t_in_hook = 0;
    }
    void *p = real_malloc(sz);
    if (g_track_alloc && !t_in_hook && p) {
        t_in_hook = 1;
        uintptr_t frames[ALLOC_FRAMES];
        capture_alloc_frames(frames, (uintptr_t)__builtin_return_address(0));
        record_alloc(p, sz, frames);
        t_in_hook = 0;
    }
    return p;
}

void *calloc(size_t n, size_t sz) {
    if (!g_alloc_ready) {
        if (t_in_hook) {
            size_t total = ((n * sz) + 15) & ~((size_t)15);
            if (g_bootstrap_off + total <= sizeof(g_bootstrap_buf)) {
                void *p = &g_bootstrap_buf[g_bootstrap_off];
                g_bootstrap_off += total;
                return p;
            }
            return NULL;
        }
        t_in_hook = 1;
        init_alloc_syms();
        t_in_hook = 0;
    }
    void *p = real_calloc(n, sz);
    if (g_track_alloc && !t_in_hook && p) {
        t_in_hook = 1;
        uintptr_t frames[ALLOC_FRAMES];
        capture_alloc_frames(frames, (uintptr_t)__builtin_return_address(0));
        record_alloc(p, n * sz, frames);
        t_in_hook = 0;
    }
    return p;
}

void *realloc(void *ptr, size_t sz) {
    if (ptr >= (void *)g_bootstrap_buf && ptr < (void *)(g_bootstrap_buf + sizeof(g_bootstrap_buf))) {
        void *np = malloc(sz);
        if (np) memcpy(np, ptr, sz);
        return np;
    }
    if (!g_alloc_ready) {
        t_in_hook = 1;
        init_alloc_syms();
        t_in_hook = 0;
    }
    if (g_track_alloc && !t_in_hook && ptr) {
        t_in_hook = 1;
        record_free(ptr);
        t_in_hook = 0;
    }
    void *p = real_realloc(ptr, sz);
    if (g_track_alloc && !t_in_hook && p) {
        t_in_hook = 1;
        uintptr_t frames[ALLOC_FRAMES];
        capture_alloc_frames(frames, (uintptr_t)__builtin_return_address(0));
        record_alloc(p, sz, frames);
        t_in_hook = 0;
    }
    return p;
}

void free(void *ptr) {
    if (!ptr) return;
    if (ptr >= (void *)g_bootstrap_buf && ptr < (void *)(g_bootstrap_buf + sizeof(g_bootstrap_buf))) {
        return;
    }
    if (!g_alloc_ready) {
        t_in_hook = 1;
        init_alloc_syms();
        t_in_hook = 0;
    }
    if (g_track_alloc && !t_in_hook) {
        t_in_hook = 1;
        record_free(ptr);
        t_in_hook = 0;
    }
    real_free(ptr);
}

static void dump_results(void) {
    if (__atomic_exchange_n(&g_dumped, 1, __ATOMIC_SEQ_CST)) return;
    g_sampling_active = 0;
    g_track_alloc = 0;

    struct itimerval z;
    memset(&z, 0, sizeof(z));
    setitimer(ITIMER_PROF, &z, NULL);

    if (g_out_maps[0]) {
        FILE *mf = fopen(g_out_maps, "w");
        if (mf) {
            fprintf(mf, "MAIN_BASE %lx\n", (unsigned long)g_main_base);
            for (int i = 0; i < g_num_maps; i++) {
                if (g_maps[i].exec && g_maps[i].is_main) {
                    fprintf(mf, "MAIN_EXEC %lx %lx %lx\n",
                            (unsigned long)g_maps[i].start,
                            (unsigned long)g_maps[i].end,
                            (unsigned long)g_maps[i].offset);
                }
            }
            fclose(mf);
        }
    }

    if (g_out_raw[0]) {
        FILE *sf = fopen(g_out_raw, "w");
        if (sf) {
            uint64_t n = g_sample_idx;
            if (n > MAX_SAMPLES) n = MAX_SAMPLES;
            for (uint64_t i = 0; i < n; i++) {
                uint32_t d = g_samples[i].depth;
                if (d == 0) continue;
                for (uint32_t j = 0; j < d; j++) {
                    if (j) fputc(';', sf);
                    fprintf(sf, "%lx", (unsigned long)g_samples[i].pcs[j]);
                }
                fputc('\n', sf);
            }
            fclose(sf);
        }
    }

    if (g_out_alloc[0]) {
        FILE *af = fopen(g_out_alloc, "w");
        if (af) {
            for (uint32_t i = 0; i < ALLOC_SLOTS; i++) {
                if (g_alloc_slots[i].frames[0] != 0) {
                    for (int f = 0; f < ALLOC_FRAMES; f++) {
                        if (f) fputc(',', af);
                        fprintf(af, "%lx", (unsigned long)g_alloc_slots[i].frames[f]);
                    }
                    fprintf(af, "\t%llu\t%llu\t%lld\t%lld\n",
                            (unsigned long long)g_alloc_slots[i].count,
                            (unsigned long long)g_alloc_slots[i].bytes,
                            (long long)g_alloc_slots[i].live_count,
                            (long long)g_alloc_slots[i].live_bytes);
                }
            }
            fclose(af);
        }
    }
}

static void sigprof_start_handler(int sig) {
    (void)sig;
    __atomic_store_n(&g_sample_idx, 0, __ATOMIC_SEQ_CST);
    __atomic_store_n(&g_sampling_active, 1, __ATOMIC_SEQ_CST);
    if (g_out_alloc[0]) {
        __atomic_store_n(&g_track_alloc, 1, __ATOMIC_SEQ_CST);
    }
}

static void sigprof_stop_handler(int sig) {
    (void)sig;
    __atomic_store_n(&g_sampling_active, 0, __ATOMIC_SEQ_CST);
    __atomic_store_n(&g_track_alloc, 0, __ATOMIC_SEQ_CST);
}

__attribute__((constructor))
static void prof_init(void) {
    init_alloc_syms();
    load_maps();
    const char *raw = getenv("XB_PROF_RAW");
    const char *al = getenv("XB_PROF_ALLOC");
    const char *mp = getenv("XB_PROF_MAPS");
    const char *arm_s = getenv("XB_PROF_ARMED");
    int armed = (!arm_s || arm_s[0] != '0');
    if (raw) strncpy(g_out_raw, raw, sizeof(g_out_raw) - 1);
    if (al) strncpy(g_out_alloc, al, sizeof(g_out_alloc) - 1);
    if (mp) strncpy(g_out_maps, mp, sizeof(g_out_maps) - 1);

    if (al && al[0] && armed) {
        g_track_alloc = 1;
    }

    const char *hz_s = getenv("XB_PROF_HZ");
    int hz = hz_s ? atoi(hz_s) : 499;
    if (hz < 10) hz = 10;
    if (hz > 2000) hz = 2000;

    if ((raw && raw[0]) || (al && al[0])) {
        // Use SIGRTMIN+2 / SIGRTMIN+3 to avoid colliding with SIGUSR2 (hot restart).
        struct sigaction s1;
        memset(&s1, 0, sizeof(s1));
        s1.sa_handler = sigprof_start_handler;
        s1.sa_flags = SA_RESTART;
        sigemptyset(&s1.sa_mask);
        sigaction(SIGRTMIN + 2, &s1, NULL);

        struct sigaction s2;
        memset(&s2, 0, sizeof(s2));
        s2.sa_handler = sigprof_stop_handler;
        s2.sa_flags = SA_RESTART;
        sigemptyset(&s2.sa_mask);
        sigaction(SIGRTMIN + 3, &s2, NULL);
    }

    if (raw && raw[0]) {
        struct sigaction sa;
        memset(&sa, 0, sizeof(sa));
        sa.sa_sigaction = sigprof_handler;
        sa.sa_flags = SA_SIGINFO | SA_RESTART;
        sigemptyset(&sa.sa_mask);
        sigaction(SIGPROF, &sa, NULL);

        g_sampling_active = armed ? 1 : 0;
        struct itimerval it;
        memset(&it, 0, sizeof(it));
        it.it_interval.tv_sec = 0;
        it.it_interval.tv_usec = 1000000 / hz;
        it.it_value = it.it_interval;
        setitimer(ITIMER_PROF, &it, NULL);
    }

    atexit(dump_results);
}

__attribute__((destructor))
static void prof_fini(void) {
    dump_results();
}
'''


def ensure_sampler_so() -> str:
    need_build = not os.path.isfile(SAMPLER_SO)
    if not need_build and os.path.isfile(SAMPLER_C):
        try:
            with open(SAMPLER_C, "r", encoding="utf-8") as fh:
                if fh.read() != SAMPLER_SOURCE:
                    need_build = True
        except OSError:
            need_build = True
    if need_build:
        with open(SAMPLER_C, "w", encoding="utf-8") as fh:
            fh.write(SAMPLER_SOURCE)
        cmd = ["gcc", "-O2", "-shared", "-fPIC", "-fno-omit-frame-pointer", SAMPLER_C, "-o", SAMPLER_SO, "-ldl", "-pthread"]
        res = subprocess.run(cmd, capture_output=True, text=True, check=False)
        if res.returncode != 0:
            raise RuntimeError(f"Failed to compile sampler {SAMPLER_SO}: {res.stderr}")
    return SAMPLER_SO


def load_symbols(binary: str) -> tuple[list[int], list[str]]:
    res = subprocess.run(["nm", "-n", "-C", binary], capture_output=True, text=True, check=False)
    addrs: list[int] = []
    names: list[str] = []
    if res.returncode == 0:
        for line in res.stdout.splitlines():
            parts = line.split(None, 2)
            if len(parts) < 3:
                continue
            addr_s, typ, name = parts
            if typ not in ("T", "t", "W", "w"):
                continue
            try:
                addr = int(addr_s, 16)
            except ValueError:
                continue
            addrs.append(addr)
            names.append(name)
    return addrs, names


def read_main_base(maps_path: str) -> tuple[int, list[tuple[int, int]]]:
    base = 0
    ranges: list[tuple[int, int]] = []
    if not os.path.isfile(maps_path):
        return base, ranges
    with open(maps_path, "r", encoding="utf-8") as fh:
        for line in fh:
            parts = line.split()
            if parts and parts[0] == "MAIN_BASE" and len(parts) >= 2:
                base = int(parts[1], 16)
            elif parts and parts[0] == "MAIN_EXEC" and len(parts) >= 4:
                ranges.append((int(parts[1], 16), int(parts[2], 16)))
    return base, ranges


def resolve_pc(
    pc: int,
    main_base: int,
    main_ranges: list[tuple[int, int]],
    sym_addrs: list[int],
    sym_names: list[str],
) -> str:
    in_main = any(lo <= pc < hi for lo, hi in main_ranges)
    if not in_main:
        return "external/libc"
    rel = pc - main_base if main_base else pc
    if sym_addrs:
        idx = bisect.bisect_right(sym_addrs, rel) - 1
        if idx >= 0:
            sym = sym_names[idx]
            if rel - sym_addrs[idx] < 0x100000:
                return sym
    return f"0x{rel:x}"


def analyze_profile(
    binary: str,
    raw_path: str,
    alloc_path: str,
    maps_path: str,
    folded_path: Optional[str],
    limit: int = 20,
) -> dict[str, Any]:
    sym_addrs, sym_names = load_symbols(binary)
    main_base, main_ranges = read_main_base(maps_path)

    self_counts: Counter[str] = Counter()
    incl_counts: Counter[str] = Counter()
    folded_counts: Counter[str] = Counter()
    total_samples = 0

    if os.path.isfile(raw_path):
        with open(raw_path, "r", encoding="utf-8") as fh:
            for line in fh:
                line = line.strip()
                if not line:
                    continue
                pcs = [int(x, 16) for x in line.split(";") if x]
                if not pcs:
                    continue
                total_samples += 1
                frames = [resolve_pc(pc, main_base, main_ranges, sym_addrs, sym_names) for pc in pcs]
                self_counts[frames[0]] += 1
                seen = set()
                for fr in frames:
                    if fr not in seen:
                        incl_counts[fr] += 1
                        seen.add(fr)
                # Folded flamegraph format is root;...;leaf count
                folded_counts[";".join(reversed(frames))] += 1

    if folded_path:
        os.makedirs(os.path.dirname(os.path.abspath(folded_path)), exist_ok=True)
        with open(folded_path, "w", encoding="utf-8") as fh:
            for stack, cnt in folded_counts.most_common():
                fh.write(f"{stack} {cnt}\n")

    alloc_by_sym: dict[str, list[int]] = defaultdict(lambda: [0, 0, 0, 0])
    total_alloc_bytes = 0
    total_alloc_count = 0
    if os.path.isfile(alloc_path):
        with open(alloc_path, "r", encoding="utf-8") as fh:
            for line in fh:
                parts = line.strip().split("\t")
                if len(parts) == 5:
                    addrs = [int(x, 16) for x in parts[0].split(",") if x and x != "0"]
                    cnt = int(parts[1])
                    byt = int(parts[2])
                    lcnt = int(parts[3])
                    lbyt = int(parts[4])
                elif len(parts) == 6:
                    addrs = [int(parts[0], 16)]
                    if int(parts[1], 16):
                        addrs.append(int(parts[1], 16))
                    cnt = int(parts[2])
                    byt = int(parts[3])
                    lcnt = int(parts[4])
                    lbyt = int(parts[5])
                else:
                    continue
                syms = [resolve_pc(a, main_base, main_ranges, sym_addrs, sym_names) for a in addrs]
                key = " <- ".join(syms) if syms else "?"
                row = alloc_by_sym[key]
                row[0] += cnt
                row[1] += byt
                row[2] += lcnt
                row[3] += lbyt
                total_alloc_count += cnt
                total_alloc_bytes += byt

    top_self = [
        {"fn": k, "samples": v, "pct": round(100.0 * v / max(1, total_samples), 2)}
        for k, v in self_counts.most_common(limit)
    ]
    top_incl = [
        {"fn": k, "samples": v, "pct": round(100.0 * v / max(1, total_samples), 2)}
        for k, v in incl_counts.most_common(limit)
    ]
    top_alloc_bytes = [
        {"site": k, "count": v[0], "bytes": v[1], "mib": round(v[1] / (1024.0 * 1024.0), 2)}
        for k, v in sorted(alloc_by_sym.items(), key=lambda kv: kv[1][1], reverse=True)[:limit]
    ]
    top_heap_live = [
        {"site": k, "live_count": v[2], "live_bytes": v[3], "live_mib": round(v[3] / (1024.0 * 1024.0), 2)}
        for k, v in sorted(alloc_by_sym.items(), key=lambda kv: kv[1][3], reverse=True)[:limit]
        if v[3] > 0
    ]
    return {
        "binary": binary,
        "symbols_loaded": len(sym_addrs),
        "total_samples": total_samples,
        "total_alloc_count": total_alloc_count,
        "total_alloc_mib": round(total_alloc_bytes / (1024.0 * 1024.0), 2),
        "folded_path": folded_path,
        "top_self": top_self,
        "top_incl": top_incl,
        "top_alloc_bytes": top_alloc_bytes,
        "top_heap_live": top_heap_live,
    }


def main() -> int:
    ap = argparse.ArgumentParser(description="XBeichen Perf v2 profiler driver")
    ap.add_argument("--bin", required=True, help="Symbolicated xbeichen binary (--symbols)")
    ap.add_argument("--suite", default="stream20", choices=["idle20", "stream20", "mobs500"])
    ap.add_argument("--folded", default="/tmp/xb_perf_v2.folded")
    ap.add_argument("--hz", type=int, default=499)
    ap.add_argument("--vanilla-preset", action="store_true", help="Forward --vanilla-preset to perf_v2_bench.py")
    ap.add_argument("--vanilla-data", default=None, help="Forward --vanilla-data DIR to perf_v2_bench.py")
    ap.add_argument("--players", type=int, default=20)
    ap.add_argument("--borders", type=int, default=6)
    ap.add_argument("--tp-radius", type=float, default=None, help="Override initial /tp radius (default: bench preset)")
    ap.add_argument("--vd", type=int, default=6)
    ap.add_argument("--threads", type=int, default=4)
    ap.add_argument("--idle-duration", type=float, default=None, help="Minimum idle20 duration seconds")
    ap.add_argument("--mobs-count", type=int, default=500)
    ap.add_argument("--mobs-duration", type=float, default=10.0)
    ap.add_argument("--port-base", type=int, default=31120)
    ap.add_argument("--limit", type=int, default=20)
    ap.add_argument("--no-alloc", action="store_true")
    ap.add_argument("--window-only", action="store_true", help="Sample CPU & allocs ONLY inside active window (SIGRTMIN+2/SIGRTMIN+3)")
    ap.add_argument("--taskset-server", default=None)
    ap.add_argument("--json-out", default=None)
    args = ap.parse_args()

    import signal

    so_path = ensure_sampler_so()
    with tempfile.TemporaryDirectory(prefix="xb-prof-data-") as td:
        raw_path = os.path.join(td, "samples.raw")
        alloc_path = os.path.join(td, "alloc.tsv") if not args.no_alloc else ""
        maps_path = os.path.join(td, "maps.txt")
        wrapper = os.path.join(td, "xb_wrap.sh")
        with open(wrapper, "w", encoding="utf-8") as fh:
            fh.write("#!/usr/bin/env bash\n")
            fh.write(f'export LD_PRELOAD="{so_path}"\n')
            fh.write(f'export XB_PROF_RAW="{raw_path}"\n')
            fh.write(f'export XB_PROF_ALLOC="{alloc_path}"\n')
            fh.write(f'export XB_PROF_MAPS="{maps_path}"\n')
            fh.write(f'export XB_PROF_HZ="{args.hz}"\n')
            fh.write(f'export XB_PROF_ARMED="{"0" if args.window_only else "1"}"\n')
            fh.write(f'exec "{args.bin}" "$@"\n')
        os.chmod(wrapper, 0o755)

        bench_argv = [
            "--bin",
            wrapper,
            "--suite",
            args.suite,
            "--vd",
            str(args.vd),
            "--threads",
            str(args.threads),
            "--players",
            str(args.players),
            "--borders",
            str(args.borders),
            "--mobs-count",
            str(args.mobs_count),
            "--mobs-duration",
            str(args.mobs_duration),
            "--port-base",
            str(args.port_base),
        ]
        if args.vanilla_preset:
            bench_argv.append("--vanilla-preset")
        if args.vanilla_data is not None:
            bench_argv.extend(["--vanilla-data", args.vanilla_data])
        if args.tp_radius is not None:
            bench_argv.extend(["--tp-radius", str(args.tp_radius)])
        if args.idle_duration is not None:
            bench_argv.extend(["--idle-duration", str(args.idle_duration)])
        if args.taskset_server:
            bench_argv.extend(["--taskset-server", args.taskset_server])
        b_args = bench.parse_args(bench_argv)
        sig_start = signal.SIGRTMIN + 2
        sig_stop = signal.SIGRTMIN + 3

        def run_with_cpu_hook(suite_fn, target_name: str):
            if not args.window_only:
                return suite_fn(b_args, args.port_base)
            orig_read_cpu = bench.read_proc_cpu_s
            call_state = {"n": 0}

            def hooked_read_cpu(pid: int) -> Optional[float]:
                if sys._getframe(1).f_code.co_name == target_name:
                    call_state["n"] += 1
                    if call_state["n"] == 1:
                        os.kill(pid, sig_start)
                    elif call_state["n"] == 2:
                        os.kill(pid, sig_stop)
                return orig_read_cpu(pid)

            bench.read_proc_cpu_s = hooked_read_cpu
            try:
                return suite_fn(b_args, args.port_base)
            finally:
                bench.read_proc_cpu_s = orig_read_cpu

        if args.suite == "stream20":
            on_start = (lambda pid: os.kill(pid, sig_start)) if args.window_only else None
            on_end = (lambda pid: os.kill(pid, sig_stop)) if args.window_only else None
            bench_res = bench.run_suite_stream20(
                b_args, args.port_base, on_window_start=on_start, on_window_end=on_end
            )
        elif args.suite == "idle20":
            bench_res = run_with_cpu_hook(bench.run_suite_idle20, "run_suite_idle20")
        else:
            bench_res = run_with_cpu_hook(bench.run_suite_mobs500, "run_suite_mobs500")

        prof = analyze_profile(args.bin, raw_path, alloc_path, maps_path, args.folded, limit=args.limit)
        print(f"\n=== PROFILE: {args.suite} ({args.bin}) ===")
        print(f"Symbols: {prof['symbols_loaded']} | Samples: {prof['total_samples']} | Folded: {args.folded}")
        print(f"Total Allocs: {prof['total_alloc_count']} ({prof['total_alloc_mib']} MiB)")
        print("\n--- TOP SELF CPU ---")
        for row in prof["top_self"]:
            print(f"  {row['pct']:6.2f}% ({row['samples']:6d})  {row['fn']}")
        print("\n--- TOP INCLUSIVE CPU ---")
        for row in prof["top_incl"]:
            print(f"  {row['pct']:6.2f}% ({row['samples']:6d})  {row['fn']}")
        if prof["top_alloc_bytes"]:
            print("\n--- TOP ALLOC SITES (TOTAL BYTES) ---")
            for row in prof["top_alloc_bytes"]:
                print(f"  {row['mib']:8.2f} MiB ({row['count']:8d}x)  {row['site']}")
        if prof["top_heap_live"]:
            print("\n--- TOP HEAP LIVE AT EXIT ---")
            for row in prof["top_heap_live"]:
                print(f"  {row['live_mib']:8.2f} MiB ({row['live_count']:8d} live)  {row['site']}")

        if args.json_out:
            import json
            with open(args.json_out, "w", encoding="utf-8") as fh:
                json.dump({"bench": bench_res, "profile": prof}, fh, indent=2)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
