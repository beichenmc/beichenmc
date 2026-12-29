#ifndef XB_PLUGINS_DL_WIN32_H
#define XB_PLUGINS_DL_WIN32_H

#ifdef _WIN32

#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#ifndef NOMINMAX
#define NOMINMAX
#endif
#if !defined(_WIN32_WINNT) || (_WIN32_WINNT < 0x0601)
#undef _WIN32_WINNT
#define _WIN32_WINNT 0x0601
#endif

/* winsock2.h must precede windows.h on both MSVC and MinGW. */
#include <winsock2.h>
#include <ws2tcpip.h>
#include <windows.h>

#include <errno.h>
#include <limits.h>
#include <malloc.h>
#include <setjmp.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef uint32_t (*xb_w32_abi_fn)(void);
typedef int32_t (*xb_w32_on_event_fn)(uint64_t ctx_handle);

#if defined(_MSC_VER)
#define XB_W32_TLS __declspec(thread)
#else
#define XB_W32_TLS _Thread_local
#endif

#if defined(_MSC_VER) && !defined(__MINGW32__)
#define XB_W32_USE_SEH 1
#else
#define XB_W32_USE_SEH 0
#endif

static __inline LONG xb_w32_atomic_load_long(const volatile LONG *p) {
#if defined(_MSC_VER)
    return InterlockedCompareExchange((volatile LONG *)p, 0, 0);
#else
    return __atomic_load_n(p, __ATOMIC_ACQUIRE);
#endif
}

static __inline void xb_w32_atomic_store_long(volatile LONG *p, LONG v) {
#if defined(_MSC_VER)
    InterlockedExchange(p, v);
#else
    __atomic_store_n(p, v, __ATOMIC_RELEASE);
#endif
}

static __inline void xb_w32_format_error(DWORD code, char *buf, size_t cap) {
    if (!buf || cap == 0) {
        return;
    }
    DWORD n = FormatMessageA(
        FORMAT_MESSAGE_FROM_SYSTEM | FORMAT_MESSAGE_IGNORE_INSERTS,
        NULL,
        code,
        MAKELANGID(LANG_NEUTRAL, SUBLANG_DEFAULT),
        buf,
        (DWORD)((cap > (size_t)UINT_MAX) ? UINT_MAX : cap),
        NULL);
    if (n == 0) {
        snprintf(buf, cap, "Win32 error %lu", (unsigned long)code);
        return;
    }
    while (n > 0 && (buf[n - 1] == '\r' || buf[n - 1] == '\n' || buf[n - 1] == ' ')) {
        buf[--n] = '\0';
    }
    if (n == 0) {
        snprintf(buf, cap, "Win32 error %lu", (unsigned long)code);
    }
}

/* Convert UTF-8 string to heap-allocated UTF-16 string (caller frees). */
static __inline wchar_t *xb_w32_utf8_to_wide(const char *utf8, char *err_buf, size_t err_cap) {
    if (!utf8) {
        if (err_buf && err_cap > 0) {
            snprintf(err_buf, err_cap, "null UTF-8 path");
        }
        return NULL;
    }
    int needed = MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, utf8, -1, NULL, 0);
    if (needed <= 0) {
        xb_w32_format_error(GetLastError(), err_buf, err_cap);
        return NULL;
    }
    wchar_t *wide = (wchar_t *)malloc((size_t)needed * sizeof(wchar_t));
    if (!wide) {
        if (err_buf && err_cap > 0) {
            snprintf(err_buf, err_cap, "out of memory converting UTF-8 path");
        }
        return NULL;
    }
    int written = MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, utf8, -1, wide, needed);
    if (written <= 0) {
        DWORD err = GetLastError();
        free(wide);
        xb_w32_format_error(err, err_buf, err_cap);
        return NULL;
    }
    return wide;
}

static __inline FILE *xb_w32_fopen_rb(const char *utf8_path, int *out_missing) {
    if (out_missing) {
        *out_missing = 0;
    }
    wchar_t *wpath = xb_w32_utf8_to_wide(utf8_path, NULL, 0);
    if (!wpath) {
        return NULL;
    }
    DWORD attrs = GetFileAttributesW(wpath);
    if (attrs == INVALID_FILE_ATTRIBUTES) {
        DWORD err = GetLastError();
        free(wpath);
        if (out_missing && (err == ERROR_FILE_NOT_FOUND || err == ERROR_PATH_NOT_FOUND)) {
            *out_missing = 1;
        }
        return NULL;
    }
    if ((attrs & FILE_ATTRIBUTE_DIRECTORY) != 0) {
        free(wpath);
        return NULL;
    }
    FILE *fp = _wfopen(wpath, L"rb");
    free(wpath);
    if (!fp && out_missing && errno == ENOENT) {
        *out_missing = 1;
    }
    return fp;
}

/* ------------------------------------------------------------------------- */
/* Winsock2 one-time initialization                                          */
/* ------------------------------------------------------------------------- */

static INIT_ONCE g_xb_w32_wsa_once = INIT_ONCE_STATIC_INIT;
static DWORD g_xb_w32_wsa_error = 0;

static BOOL CALLBACK xb_w32_wsa_init_cb(PINIT_ONCE once, PVOID param, PVOID *ctx) {
    (void)once;
    (void)param;
    (void)ctx;
    WSADATA wsa;
    int rc = WSAStartup(MAKEWORD(2, 2), &wsa);
    if (rc != 0) {
        g_xb_w32_wsa_error = (DWORD)rc;
        return FALSE;
    }
    g_xb_w32_wsa_error = 0;
    return TRUE;
}

static __inline int xb_w32_ensure_winsock(char *err_buf, size_t err_cap) {
    if (!InitOnceExecuteOnce(&g_xb_w32_wsa_once, xb_w32_wsa_init_cb, NULL, NULL)) {
        DWORD code = g_xb_w32_wsa_error ? g_xb_w32_wsa_error : GetLastError();
        if (err_buf && err_cap > 0) {
            snprintf(err_buf, err_cap, "WSAStartup failed (code=%lu)", (unsigned long)code);
        }
        return -1;
    }
    return 0;
}

/* ------------------------------------------------------------------------- */
/* Dynamic library helpers (LoadLibraryW / GetProcAddress / FreeLibrary)     */
/* ------------------------------------------------------------------------- */

static __inline void *xb_w32_dlopen(const char *path, char *err_buf, size_t err_cap) {
    wchar_t *wpath = xb_w32_utf8_to_wide(path, err_buf, err_cap);
    if (!wpath) {
        return NULL;
    }
    SetLastError(0);
    HMODULE mod = LoadLibraryW(wpath);
    DWORD err = mod ? 0 : GetLastError();
    free(wpath);
    if (!mod) {
        xb_w32_format_error(err, err_buf, err_cap);
        return NULL;
    }
    return (void *)mod;
}

static __inline void *xb_w32_dlsym(void *handle, const char *symbol, char *err_buf, size_t err_cap) {
    if (!handle || !symbol || symbol[0] == '\0') {
        if (err_buf && err_cap > 0) {
            snprintf(err_buf, err_cap, "invalid library handle or symbol name");
        }
        return NULL;
    }
    SetLastError(0);
    FARPROC proc = GetProcAddress((HMODULE)handle, symbol);
    if (!proc) {
        xb_w32_format_error(GetLastError(), err_buf, err_cap);
        return NULL;
    }
    return (void *)(uintptr_t)proc;
}

/* ------------------------------------------------------------------------- */
/* Exception containment (native SEH on MSVC/Clang-cl, VEH+setjmp on MinGW)  */
/* ------------------------------------------------------------------------- */

static __inline int xb_w32_trap_code_slot(DWORD code) {
    switch (code) {
        case EXCEPTION_ACCESS_VIOLATION:         return 1;
        case EXCEPTION_DATATYPE_MISALIGNMENT:    return 2;
        case EXCEPTION_IN_PAGE_ERROR:            return 3;
        case EXCEPTION_ARRAY_BOUNDS_EXCEEDED:    return 4;
        case EXCEPTION_FLT_DENORMAL_OPERAND:     return 5;
        case EXCEPTION_FLT_DIVIDE_BY_ZERO:       return 6;
        case EXCEPTION_FLT_INEXACT_RESULT:       return 7;
        case EXCEPTION_FLT_INVALID_OPERATION:    return 8;
        case EXCEPTION_FLT_OVERFLOW:             return 9;
        case EXCEPTION_FLT_STACK_CHECK:          return 10;
        case EXCEPTION_FLT_UNDERFLOW:            return 11;
        case EXCEPTION_INT_DIVIDE_BY_ZERO:       return 12;
        case EXCEPTION_INT_OVERFLOW:             return 13;
        case EXCEPTION_ILLEGAL_INSTRUCTION:      return 14;
        case EXCEPTION_PRIV_INSTRUCTION:         return 15;
        case EXCEPTION_STACK_OVERFLOW:           return 16;
        case EXCEPTION_BREAKPOINT:               return 17;
        case EXCEPTION_SINGLE_STEP:              return 18;
        default:                                 return 0;
    }
}

static __inline const char *xb_w32_exception_name(DWORD code) {
    switch (code) {
        case EXCEPTION_ACCESS_VIOLATION:         return "EXCEPTION_ACCESS_VIOLATION";
        case EXCEPTION_DATATYPE_MISALIGNMENT:    return "EXCEPTION_DATATYPE_MISALIGNMENT";
        case EXCEPTION_IN_PAGE_ERROR:            return "EXCEPTION_IN_PAGE_ERROR";
        case EXCEPTION_ARRAY_BOUNDS_EXCEEDED:    return "EXCEPTION_ARRAY_BOUNDS_EXCEEDED";
        case EXCEPTION_FLT_DENORMAL_OPERAND:     return "EXCEPTION_FLT_DENORMAL_OPERAND";
        case EXCEPTION_FLT_DIVIDE_BY_ZERO:       return "EXCEPTION_FLT_DIVIDE_BY_ZERO";
        case EXCEPTION_FLT_INEXACT_RESULT:       return "EXCEPTION_FLT_INEXACT_RESULT";
        case EXCEPTION_FLT_INVALID_OPERATION:    return "EXCEPTION_FLT_INVALID_OPERATION";
        case EXCEPTION_FLT_OVERFLOW:             return "EXCEPTION_FLT_OVERFLOW";
        case EXCEPTION_FLT_STACK_CHECK:          return "EXCEPTION_FLT_STACK_CHECK";
        case EXCEPTION_FLT_UNDERFLOW:            return "EXCEPTION_FLT_UNDERFLOW";
        case EXCEPTION_INT_DIVIDE_BY_ZERO:       return "EXCEPTION_INT_DIVIDE_BY_ZERO";
        case EXCEPTION_INT_OVERFLOW:             return "EXCEPTION_INT_OVERFLOW";
        case EXCEPTION_ILLEGAL_INSTRUCTION:      return "EXCEPTION_ILLEGAL_INSTRUCTION";
        case EXCEPTION_PRIV_INSTRUCTION:         return "EXCEPTION_PRIV_INSTRUCTION";
        case EXCEPTION_STACK_OVERFLOW:           return "EXCEPTION_STACK_OVERFLOW";
        case EXCEPTION_BREAKPOINT:               return "EXCEPTION_BREAKPOINT";
        case EXCEPTION_SINGLE_STEP:              return "EXCEPTION_SINGLE_STEP";
        default:                                 return "UNKNOWN_EXCEPTION";
    }
}

#if XB_W32_USE_SEH

static __inline int xb_w32_seh_filter(DWORD code, DWORD *out_code) {
    if (xb_w32_trap_code_slot(code) != 0) {
        *out_code = code;
        return EXCEPTION_EXECUTE_HANDLER;
    }
    return EXCEPTION_CONTINUE_SEARCH;
}

static __inline int32_t xb_w32_call_guarded(
    xb_w32_on_event_fn fn,
    uint64_t ctx_handle,
    char *err_buf,
    size_t err_cap
) {
    DWORD caught = 0;
    int32_t result = 0;
    __try {
        result = fn(ctx_handle);
    } __except (xb_w32_seh_filter(GetExceptionCode(), &caught)) {
        if (caught == EXCEPTION_STACK_OVERFLOW) {
            (void)_resetstkoflw();
        }
        int slot = xb_w32_trap_code_slot(caught);
        if (slot <= 0) {
            slot = 1;
        }
        if (err_buf && err_cap > 0) {
            snprintf(err_buf, err_cap, "plugin trapped with exception %s (code=0x%08lX)",
                     xb_w32_exception_name(caught), (unsigned long)caught);
        }
        result = -100 - slot;
    }
    return result;
}

static __inline int xb_w32_call_abi_guarded(
    xb_w32_abi_fn fn,
    uint32_t *out_ver,
    char *err_buf,
    size_t err_cap
) {
    DWORD caught = 0;
    int trapped = 0;
    __try {
        *out_ver = fn();
    } __except (xb_w32_seh_filter(GetExceptionCode(), &caught)) {
        if (caught == EXCEPTION_STACK_OVERFLOW) {
            (void)_resetstkoflw();
        }
        if (err_buf && err_cap > 0) {
            snprintf(err_buf, err_cap, "plugin trapped with exception %s (code=0x%08lX)",
                     xb_w32_exception_name(caught), (unsigned long)caught);
        }
        *out_ver = 0;
        trapped = 1;
    }
    return trapped;
}

#else /* MinGW / non-SEH C front-end: VEH + nested thread-local setjmp/longjmp */

#define XB_W32_MAX_TRAP_DEPTH 16

typedef struct {
    jmp_buf jmp;
    volatile LONG active;
    volatile DWORD caught_code;
} xb_w32_trap_frame_t;

static XB_W32_TLS xb_w32_trap_frame_t g_xb_w32_trap_frames[XB_W32_MAX_TRAP_DEPTH];
static XB_W32_TLS volatile LONG g_xb_w32_trap_depth = 0;

static INIT_ONCE g_xb_w32_veh_once = INIT_ONCE_STATIC_INIT;
static PVOID g_xb_w32_veh_handle = NULL;

static __inline void xb_w32_signal_fence(void) {
#if defined(__GNUC__) || defined(__clang__)
    __atomic_signal_fence(__ATOMIC_SEQ_CST);
#endif
}

static LONG CALLBACK xb_w32_veh_handler(PEXCEPTION_POINTERS info) {
    if (!info || !info->ExceptionRecord) {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    LONG d = g_xb_w32_trap_depth;
    if (d > XB_W32_MAX_TRAP_DEPTH) {
        d = XB_W32_MAX_TRAP_DEPTH;
    }
    if (d > 0) {
        xb_w32_trap_frame_t *frame = &g_xb_w32_trap_frames[d - 1];
        if (frame->active != 0) {
            DWORD code = info->ExceptionRecord->ExceptionCode;
            if (xb_w32_trap_code_slot(code) != 0) {
                frame->active = 0;
                frame->caught_code = code;
                xb_w32_signal_fence();
                g_xb_w32_trap_depth = d - 1;
                xb_w32_signal_fence();
                longjmp(frame->jmp, 1);
            }
        }
    }
    return EXCEPTION_CONTINUE_SEARCH;
}

static BOOL CALLBACK xb_w32_veh_init_cb(PINIT_ONCE once, PVOID param, PVOID *ctx) {
    (void)once;
    (void)param;
    (void)ctx;
    g_xb_w32_veh_handle = AddVectoredExceptionHandler(1, xb_w32_veh_handler);
    return (g_xb_w32_veh_handle != NULL);
}

static __inline int xb_w32_ensure_veh(char *err_buf, size_t err_cap) {
    if (!InitOnceExecuteOnce(&g_xb_w32_veh_once, xb_w32_veh_init_cb, NULL, NULL)) {
        if (err_buf && err_cap > 0) {
            snprintf(err_buf, err_cap, "AddVectoredExceptionHandler failed");
        }
        return -1;
    }
    return 0;
}

static __inline int32_t xb_w32_call_guarded(
    xb_w32_on_event_fn fn,
    uint64_t ctx_handle,
    char *err_buf,
    size_t err_cap
) {
    if (xb_w32_ensure_veh(err_buf, err_cap) != 0) {
        return -101;
    }
    LONG depth = g_xb_w32_trap_depth;
    if (depth < 0 || depth >= XB_W32_MAX_TRAP_DEPTH) {
        if (err_buf && err_cap > 0) {
            snprintf(err_buf, err_cap, "plugin trap guard nesting depth exceeded");
        }
        return -100;
    }
    xb_w32_trap_frame_t *frame = &g_xb_w32_trap_frames[depth];
    frame->active = 0;
    frame->caught_code = 0;
    int32_t result = 0;
    if (setjmp(frame->jmp) == 0) {
        frame->active = 1;
        xb_w32_signal_fence();
        g_xb_w32_trap_depth = depth + 1;
        xb_w32_signal_fence();
        result = fn(ctx_handle);
        xb_w32_signal_fence();
        g_xb_w32_trap_depth = depth;
        xb_w32_signal_fence();
        frame->active = 0;
        xb_w32_signal_fence();
    } else {
        xb_w32_signal_fence();
        g_xb_w32_trap_depth = depth;
        xb_w32_signal_fence();
        frame->active = 0;
        xb_w32_signal_fence();
        DWORD caught = frame->caught_code;
#if defined(__MINGW64_VERSION_MAJOR) || defined(_MSC_VER)
        if (caught == EXCEPTION_STACK_OVERFLOW) {
            (void)_resetstkoflw();
        }
#endif
        int slot = xb_w32_trap_code_slot(caught);
        if (slot <= 0) {
            slot = 1;
        }
        if (err_buf && err_cap > 0) {
            snprintf(err_buf, err_cap, "plugin trapped with exception %s (code=0x%08lX)",
                     xb_w32_exception_name(caught), (unsigned long)caught);
        }
        result = -100 - slot;
    }
    return result;
}

static __inline int xb_w32_call_abi_guarded(
    xb_w32_abi_fn fn,
    uint32_t *out_ver,
    char *err_buf,
    size_t err_cap
) {
    if (xb_w32_ensure_veh(err_buf, err_cap) != 0) {
        *out_ver = 0;
        return 1;
    }
    LONG depth = g_xb_w32_trap_depth;
    if (depth < 0 || depth >= XB_W32_MAX_TRAP_DEPTH) {
        if (err_buf && err_cap > 0) {
            snprintf(err_buf, err_cap, "plugin trap guard nesting depth exceeded");
        }
        *out_ver = 0;
        return 1;
    }
    xb_w32_trap_frame_t *frame = &g_xb_w32_trap_frames[depth];
    frame->active = 0;
    frame->caught_code = 0;
    int trapped = 0;
    if (setjmp(frame->jmp) == 0) {
        frame->active = 1;
        xb_w32_signal_fence();
        g_xb_w32_trap_depth = depth + 1;
        xb_w32_signal_fence();
        *out_ver = fn();
        xb_w32_signal_fence();
        g_xb_w32_trap_depth = depth;
        xb_w32_signal_fence();
        frame->active = 0;
        xb_w32_signal_fence();
    } else {
        xb_w32_signal_fence();
        g_xb_w32_trap_depth = depth;
        xb_w32_signal_fence();
        frame->active = 0;
        xb_w32_signal_fence();
        DWORD caught = frame->caught_code;
#if defined(__MINGW64_VERSION_MAJOR) || defined(_MSC_VER)
        if (caught == EXCEPTION_STACK_OVERFLOW) {
            (void)_resetstkoflw();
        }
#endif
        if (err_buf && err_cap > 0) {
            snprintf(err_buf, err_cap, "plugin trapped with exception %s (code=0x%08lX)",
                     xb_w32_exception_name(caught), (unsigned long)caught);
        }
        *out_ver = 0;
        trapped = 1;
    }
    return trapped;
}

#endif /* XB_W32_USE_SEH */

#endif /* _WIN32 */

#endif /* XB_PLUGINS_DL_WIN32_H */
