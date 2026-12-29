#if defined(_WIN32)
/* Windows has no Unix SCM_RIGHTS FD passing or fork-based hot standby.
 * Every handoff / restart entrypoint fails closed with -ENOTSUP/-ENOSYS
 * without dropping or tearing down the live server process. */
#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#include <errno.h>
#include <stddef.h>
#include <stdint.h>
#include <windows.h>

#if defined(ENOTSUP)
#define XB_HR_ERR_UNSUPPORTED (-ENOTSUP)
#elif defined(ENOSYS)
#define XB_HR_ERR_UNSUPPORTED (-ENOSYS)
#elif defined(EOPNOTSUPP)
#define XB_HR_ERR_UNSUPPORTED (-EOPNOTSUPP)
#else
#define XB_HR_ERR_UNSUPPORTED (-1)
#endif

static volatile LONG xb_hr_win_stop_flag = 0;
static volatile LONG xb_hr_win_forward_signal = 0;
static volatile LONG xb_hr_win_handler_mode = 0; /* 1 = worker, 2 = supervisor */

static BOOL WINAPI xb_hr_win_console_ctrl(DWORD ctrl_type) {
    int32_t sig = 0;
    switch (ctrl_type) {
        case CTRL_C_EVENT:
            sig = 2; /* SIGINT */
            break;
        case CTRL_BREAK_EVENT:
        case CTRL_CLOSE_EVENT:
        case CTRL_SHUTDOWN_EVENT:
            sig = 15; /* SIGTERM */
            break;
        default:
            return FALSE;
    }
    LONG mode = InterlockedCompareExchange(&xb_hr_win_handler_mode, 0, 0);
    if (mode == 2) {
        InterlockedExchange(&xb_hr_win_forward_signal, (LONG)sig);
        return TRUE;
    }
    InterlockedExchange(&xb_hr_win_stop_flag, 1);
    return TRUE;
}

int32_t xb_hr_socketpair(int32_t *sv, size_t sv_len) {
    (void)sv;
    (void)sv_len;
    return XB_HR_ERR_UNSUPPORTED;
}

int64_t xb_hr_send_fds(int32_t sock, const uint8_t *data, size_t data_len,
                       const int32_t *fds, size_t nfds) {
    (void)sock;
    (void)data;
    (void)data_len;
    (void)fds;
    (void)nfds;
    return (int64_t)XB_HR_ERR_UNSUPPORTED;
}

int64_t xb_hr_recv_fds(int32_t sock, uint8_t *buf, size_t len,
                       int32_t *fds, size_t max_fds) {
    (void)sock;
    (void)buf;
    (void)len;
    (void)fds;
    (void)max_fds;
    return (int64_t)XB_HR_ERR_UNSUPPORTED;
}

int64_t xb_hr_write_all(int32_t fd, const uint8_t *data, size_t len) {
    (void)fd;
    (void)data;
    (void)len;
    return (int64_t)XB_HR_ERR_UNSUPPORTED;
}

int64_t xb_hr_read_exact(int32_t fd, uint8_t *buf, size_t len) {
    (void)fd;
    (void)buf;
    (void)len;
    return (int64_t)XB_HR_ERR_UNSUPPORTED;
}

int32_t xb_hr_memfd_create(const char *name) {
    (void)name;
    return XB_HR_ERR_UNSUPPORTED;
}

int64_t xb_hr_lseek(int32_t fd, int64_t off, int32_t whence) {
    (void)fd;
    (void)off;
    (void)whence;
    return (int64_t)XB_HR_ERR_UNSUPPORTED;
}

int32_t xb_hr_close(int32_t fd) {
    if (fd < 0) return 0;
    return XB_HR_ERR_UNSUPPORTED;
}

int32_t xb_hr_set_cloexec(int32_t fd, int32_t on) {
    (void)fd;
    (void)on;
    return XB_HR_ERR_UNSUPPORTED;
}

int32_t xb_hr_dup(int32_t fd) {
    (void)fd;
    return XB_HR_ERR_UNSUPPORTED;
}

int32_t xb_hr_install_worker_signals(void) {
    InterlockedExchange(&xb_hr_win_handler_mode, 1);
    return SetConsoleCtrlHandler(xb_hr_win_console_ctrl, TRUE) ? 0 : XB_HR_ERR_UNSUPPORTED;
}

int32_t xb_hr_install_supervisor_signals(void) {
    InterlockedExchange(&xb_hr_win_handler_mode, 2);
    return SetConsoleCtrlHandler(xb_hr_win_console_ctrl, TRUE) ? 0 : XB_HR_ERR_UNSUPPORTED;
}

int32_t xb_hr_request_restart(void) {
    /* Fail closed: do not raise a restart flag on Windows. */
    return XB_HR_ERR_UNSUPPORTED;
}

int32_t xb_hr_take_restart_flag(void) {
    /* Always 0 on Windows so callers cannot tear down the live process. */
    return 0;
}

int32_t xb_hr_take_stop_flag(void) {
    return InterlockedExchange(&xb_hr_win_stop_flag, 0) ? 1 : 0;
}

int32_t xb_hr_take_forward_signal(void) {
    return (int32_t)InterlockedExchange(&xb_hr_win_forward_signal, 0);
}

int32_t xb_hr_set_subreaper(void) {
    return 0;
}

int32_t xb_hr_getpid(void) {
    return (int32_t)GetCurrentProcessId();
}

int32_t xb_hr_exit(int32_t code) {
    ExitProcess((UINT)code);
    return code;
}

int32_t xb_hr_kill(int32_t pid, int32_t sig) {
    (void)sig;
    if (pid <= 0) return -EINVAL;
    return XB_HR_ERR_UNSUPPORTED;
}

int32_t xb_hr_pid_alive(int32_t pid) {
    if (pid <= 0) return 0;
    HANDLE h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, (DWORD)pid);
    if (!h) {
        return GetLastError() == ERROR_ACCESS_DENIED ? 1 : 0;
    }
    DWORD exit_code = 0;
    int32_t alive = (GetExitCodeProcess(h, &exit_code) && exit_code == STILL_ACTIVE) ? 1 : 0;
    CloseHandle(h);
    return alive;
}

int32_t xb_hr_sleep_ms(int32_t ms) {
    if (ms <= 0) return 0;
    Sleep((DWORD)ms);
    return 0;
}

int32_t xb_hr_wait_readable(int32_t fd, int32_t timeout_ms) {
    (void)fd;
    (void)timeout_ms;
    return XB_HR_ERR_UNSUPPORTED;
}

int32_t xb_hr_wait_any(int32_t *out_pid, size_t pid_len, int32_t *out_status, size_t status_len) {
    (void)out_pid;
    (void)pid_len;
    (void)out_status;
    (void)status_len;
    return XB_HR_ERR_UNSUPPORTED;
}

int32_t xb_hr_reap(int32_t pid, int32_t *out_status, size_t status_len) {
    (void)pid;
    (void)out_status;
    (void)status_len;
    return XB_HR_ERR_UNSUPPORTED;
}

int32_t xb_hr_spawn_worker(int32_t sock_fd, int32_t strip_supervised,
                           int32_t *out_pid, size_t pid_len) {
    (void)sock_fd;
    (void)strip_supervised;
    if (out_pid && pid_len >= 1) out_pid[0] = 0;
    return XB_HR_ERR_UNSUPPORTED;
}
#else
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <poll.h>
#include <signal.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>
#if defined(__STDC_VERSION__) && __STDC_VERSION__ >= 201112L && !defined(__STDC_NO_ATOMICS__)
#include <stdatomic.h>
#if ATOMIC_INT_LOCK_FREE == 2
#define XB_HR_HAVE_LOCKFREE_ATOMIC_INT 1
#endif
#endif
#if defined(__linux__)
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/syscall.h>
#endif
#if defined(__APPLE__)
#include <mach-o/dyld.h>
#endif

#define XB_HR_MAX_FDS 200u
#define XB_HR_MAX_RECV_FDS 253u
#define XB_HR_MAX_PACKED_FDS 0xFFFFu
#define XB_HR_MAX_EXE_BYTES 65536u
#define XB_HR_MAX_CMDLINE_BYTES (1024u * 1024u)
#define XB_HR_MAX_ARGC 131072u

#if defined(MSG_NOSIGNAL)
#define XB_HR_SEND_FLAGS MSG_NOSIGNAL
#else
#define XB_HR_SEND_FLAGS 0
#endif

#if defined(__STDC_VERSION__) && __STDC_VERSION__ >= 201112L
_Static_assert(sizeof(int) == sizeof(int32_t), "SCM_RIGHTS requires 32-bit int");
#endif

static int32_t xb_hr_neg_errno(int fallback) {
    int e = errno;
    return (e > 0) ? (int32_t)(-e) : (int32_t)(-fallback);
}

static int32_t xb_hr_apply_cloexec(int fd) {
    int flags = fcntl(fd, F_GETFD);
    if (flags < 0) return xb_hr_neg_errno(EIO);
    if ((flags & FD_CLOEXEC) != 0) return 0;
    if (fcntl(fd, F_SETFD, flags | FD_CLOEXEC) < 0) return xb_hr_neg_errno(EIO);
    return 0;
}

int32_t xb_hr_socketpair(int32_t *sv, size_t sv_len) {
    if (!sv || sv_len < 2) return -EINVAL;
    int fds[2];
    int type = SOCK_STREAM;
#if defined(SOCK_CLOEXEC)
    type |= SOCK_CLOEXEC;
#endif
    if (socketpair(AF_UNIX, type, 0, fds) != 0) return xb_hr_neg_errno(EIO);
#if !defined(SOCK_CLOEXEC)
    int32_t err = xb_hr_apply_cloexec(fds[0]);
    if (err == 0) err = xb_hr_apply_cloexec(fds[1]);
    if (err != 0) {
        close(fds[0]);
        close(fds[1]);
        return err;
    }
#endif
    sv[0] = (int32_t)fds[0];
    sv[1] = (int32_t)fds[1];
    return 0;
}

int64_t xb_hr_send_fds(int32_t sock, const uint8_t *data, size_t data_len,
                       const int32_t *fds, size_t nfds) {
    if (sock < 0) return -EBADF;
    if (data_len > 0 && !data) return -EINVAL;
    if (nfds > 0 && !fds) return -EINVAL;
    if (nfds > XB_HR_MAX_FDS) return -EINVAL;
    if (data_len > (size_t)SSIZE_MAX) return -EINVAL;
    struct iovec iov;
    iov.iov_base = (data_len > 0) ? (void *)(uintptr_t)data : NULL;
    iov.iov_len = data_len;
    struct msghdr msg;
    memset(&msg, 0, sizeof(msg));
    msg.msg_iov = &iov;
    msg.msg_iovlen = 1;
    union {
        struct cmsghdr align;
        unsigned char buf[CMSG_SPACE(XB_HR_MAX_FDS * sizeof(int))];
    } cbuf;
    if (nfds > 0) {
        if (nfds > SIZE_MAX / sizeof(int)) return -EINVAL;
        size_t fd_bytes = nfds * sizeof(int);
        size_t hdr_len = (size_t)CMSG_LEN(0);
        size_t clen = (size_t)CMSG_LEN(fd_bytes);
        size_t cspace = (size_t)CMSG_SPACE(fd_bytes);
        if (cspace == 0 || cspace > sizeof(cbuf.buf) || clen < hdr_len ||
            clen > cspace || (clen - hdr_len) < fd_bytes) {
            return -EINVAL;
        }
        int fd_arr[XB_HR_MAX_FDS];
        for (size_t i = 0; i < nfds; i++) {
            if (fds[i] < 0) return -EBADF;
            fd_arr[i] = (int)fds[i];
        }
        memset(&cbuf, 0, sizeof(cbuf));
        msg.msg_control = cbuf.buf;
#if defined(__APPLE__)
        msg.msg_controllen = (socklen_t)cspace;
#else
        msg.msg_controllen = cspace;
#endif
        struct cmsghdr *c = CMSG_FIRSTHDR(&msg);
        if (!c) return -EINVAL;
        unsigned char *data_ptr = CMSG_DATA(c);
        uintptr_t base = (uintptr_t)cbuf.buf;
        uintptr_t daddr = (uintptr_t)data_ptr;
        if (daddr < base || (size_t)(daddr - base) > sizeof(cbuf.buf) ||
            fd_bytes > sizeof(cbuf.buf) - (size_t)(daddr - base)) {
            return -EINVAL;
        }
        c->cmsg_level = SOL_SOCKET;
        c->cmsg_type = SCM_RIGHTS;
#if defined(__APPLE__)
        c->cmsg_len = (socklen_t)clen;
#else
        c->cmsg_len = clen;
#endif
        memcpy(data_ptr, fd_arr, fd_bytes);
    }
    ssize_t n;
    do {
        n = sendmsg(sock, &msg, XB_HR_SEND_FLAGS);
    } while (n < 0 && errno == EINTR);
    if (n < 0) return (int64_t)xb_hr_neg_errno(EIO);
    return (int64_t)n;
}

/* Returns (bytes_read << 16) | received_fd_count, or -errno. */
int64_t xb_hr_recv_fds(int32_t sock, uint8_t *buf, size_t len,
                       int32_t *fds, size_t max_fds) {
    if (sock < 0) return -EBADF;
    if (len > 0 && !buf) return -EINVAL;
    if (max_fds > 0 && !fds) return -EINVAL;
    if (len > (size_t)SSIZE_MAX || len > (size_t)(INT64_MAX >> 16)) return -EINVAL;
    size_t fd_cap = (max_fds < (size_t)XB_HR_MAX_PACKED_FDS)
                        ? max_fds
                        : (size_t)XB_HR_MAX_PACKED_FDS;
    struct iovec iov;
    struct msghdr msg;
    union {
        struct cmsghdr align;
        unsigned char buf[CMSG_SPACE(XB_HR_MAX_RECV_FDS * sizeof(int))];
    } cbuf;
    int recv_flags = 0;
#if defined(MSG_CMSG_CLOEXEC)
    recv_flags |= MSG_CMSG_CLOEXEC;
#endif
    ssize_t n;
    do {
        iov.iov_base = (len > 0) ? (void *)buf : NULL;
        iov.iov_len = len;
        memset(&msg, 0, sizeof(msg));
        msg.msg_iov = &iov;
        msg.msg_iovlen = 1;
        if (max_fds > 0) {
            memset(&cbuf, 0, sizeof(cbuf));
            msg.msg_control = cbuf.buf;
#if defined(__APPLE__)
            msg.msg_controllen = (socklen_t)sizeof(cbuf.buf);
#else
            msg.msg_controllen = sizeof(cbuf.buf);
#endif
        }
        n = recvmsg(sock, &msg, recv_flags);
    } while (n < 0 && errno == EINTR);
    if (n < 0) return (int64_t)xb_hr_neg_errno(EIO);

    int truncated = (msg.msg_flags & MSG_CTRUNC) != 0;
    int bad_cmsg = 0;
    int overflow = 0;
    int32_t cloexec_err = 0;
    int32_t got = 0;

    if (max_fds > 0 && msg.msg_controllen > 0) {
        if (msg.msg_control != cbuf.buf) {
            bad_cmsg = 1;
        } else {
            size_t ctrl_len = (size_t)msg.msg_controllen;
            if (ctrl_len > sizeof(cbuf.buf)) {
                truncated = 1;
                ctrl_len = sizeof(cbuf.buf);
            }
            if (ctrl_len >= sizeof(struct cmsghdr)) {
                struct msghdr cmsg_view;
                memset(&cmsg_view, 0, sizeof(cmsg_view));
                cmsg_view.msg_control = cbuf.buf;
#if defined(__APPLE__)
                cmsg_view.msg_controllen = (socklen_t)ctrl_len;
#else
                cmsg_view.msg_controllen = ctrl_len;
#endif
                uintptr_t base = (uintptr_t)cbuf.buf;
                uintptr_t end = base + ctrl_len;
                size_t hdr_len = (size_t)CMSG_LEN(0);
                for (struct cmsghdr *c = CMSG_FIRSTHDR(&cmsg_view); c != NULL; ) {
                    uintptr_t cur = (uintptr_t)c;
                    if (cur < base || cur > end ||
                        (size_t)(end - cur) < sizeof(struct cmsghdr)) {
                        bad_cmsg = 1;
                        break;
                    }
                    size_t rem = (size_t)(end - cur);
                    size_t cmsg_len = (size_t)c->cmsg_len;
                    if (cmsg_len < sizeof(struct cmsghdr) || cmsg_len > rem) {
                        bad_cmsg = 1;
                        break;
                    }
                    if (c->cmsg_level == SOL_SOCKET && c->cmsg_type == SCM_RIGHTS) {
                        if (cmsg_len < hdr_len) {
                            bad_cmsg = 1;
                            break;
                        }
                        size_t bytes = cmsg_len - hdr_len;
                        const unsigned char *data_ptr = CMSG_DATA(c);
                        uintptr_t daddr = (uintptr_t)data_ptr;
                        if (daddr < cur || (size_t)(daddr - cur) > cmsg_len ||
                            cmsg_len - (size_t)(daddr - cur) < bytes ||
                            (size_t)(end - daddr) < bytes) {
                            bad_cmsg = 1;
                            break;
                        }
                        if ((bytes % sizeof(int)) != 0) bad_cmsg = 1;
                        size_t count = bytes / sizeof(int);
                        for (size_t i = 0; i < count; i++) {
                            int fd_val = -1;
                            memcpy(&fd_val, data_ptr + i * sizeof(int), sizeof(int));
                            if (fd_val < 0) {
                                bad_cmsg = 1;
                                continue;
                            }
                            if (truncated || bad_cmsg || overflow || cloexec_err != 0) {
                                close(fd_val);
                                continue;
                            }
                            if ((size_t)got < fd_cap) {
                                int32_t ce = xb_hr_apply_cloexec(fd_val);
                                if (ce != 0) {
                                    close(fd_val);
                                    cloexec_err = ce;
                                    continue;
                                }
                                fds[got++] = (int32_t)fd_val;
                            } else {
                                if (max_fds > (size_t)XB_HR_MAX_PACKED_FDS &&
                                    (size_t)got == (size_t)XB_HR_MAX_PACKED_FDS) {
                                    overflow = 1;
                                }
                                close(fd_val);
                            }
                        }
                    }
                    if (cmsg_len < hdr_len) break;
                    size_t step = (size_t)CMSG_SPACE(cmsg_len - hdr_len);
                    if (step == 0 || step > rem || (rem - step) < sizeof(struct cmsghdr)) {
                        break;
                    }
                    struct cmsghdr *next = CMSG_NXTHDR(&cmsg_view, c);
                    if (!next || (uintptr_t)next <= cur || (uintptr_t)next > end ||
                        (size_t)(end - (uintptr_t)next) < sizeof(struct cmsghdr)) {
                        break;
                    }
                    c = next;
                }
            }
        }
    }

    if (truncated || bad_cmsg || overflow || cloexec_err != 0 ||
        (uint64_t)n > (uint64_t)(INT64_MAX >> 16)) {
        for (int32_t i = 0; i < got; i++) {
            if (fds[i] >= 0) close(fds[i]);
            fds[i] = -1;
        }
        if (truncated || bad_cmsg || overflow) return -EMSGSIZE;
        if (cloexec_err != 0) return (int64_t)cloexec_err;
        return -EOVERFLOW;
    }
    return (int64_t)(((uint64_t)n << 16) | (uint64_t)(uint32_t)got);
}

int64_t xb_hr_write_all(int32_t fd, const uint8_t *data, size_t len) {
    if (fd < 0) return -EBADF;
    if (len > 0 && !data) return -EINVAL;
    if (len > (size_t)INT64_MAX) return -EINVAL;
    size_t done = 0;
    while (done < len) {
        size_t rem = len - done;
        size_t chunk = (rem > (size_t)SSIZE_MAX) ? (size_t)SSIZE_MAX : rem;
        ssize_t n = write(fd, data + done, chunk);
        if (n < 0) {
            if (errno == EINTR) continue;
            return (int64_t)xb_hr_neg_errno(EIO);
        }
        if (n == 0 || (size_t)n > chunk) return -EIO;
        done += (size_t)n;
    }
    return (int64_t)done;
}

int64_t xb_hr_read_exact(int32_t fd, uint8_t *buf, size_t len) {
    if (fd < 0) return -EBADF;
    if (len > 0 && !buf) return -EINVAL;
    if (len > (size_t)INT64_MAX) return -EINVAL;
    size_t done = 0;
    while (done < len) {
        size_t rem = len - done;
        size_t chunk = (rem > (size_t)SSIZE_MAX) ? (size_t)SSIZE_MAX : rem;
        ssize_t n = read(fd, buf + done, chunk);
        if (n < 0) {
            if (errno == EINTR) continue;
            return (int64_t)xb_hr_neg_errno(EIO);
        }
        if (n == 0) break;
        if ((size_t)n > chunk) return -EIO;
        done += (size_t)n;
    }
    return (int64_t)done;
}

int32_t xb_hr_memfd_create(const char *name) {
#if defined(__linux__)
    int fd = memfd_create((name && name[0]) ? name : "xbeichen-handoff", MFD_CLOEXEC);
    return fd < 0 ? xb_hr_neg_errno(EIO) : (int32_t)fd;
#else
    (void)name;
    char tmpl[] = "/tmp/xbeichen-handoff.XXXXXX";
    int fd = mkstemp(tmpl);
    if (fd < 0) return xb_hr_neg_errno(EIO);
    unlink(tmpl);
    int32_t err = xb_hr_apply_cloexec(fd);
    if (err != 0) {
        close(fd);
        return err;
    }
    return (int32_t)fd;
#endif
}

int64_t xb_hr_lseek(int32_t fd, int64_t off, int32_t whence) {
    if (fd < 0) return -EBADF;
    off_t target = (off_t)off;
    if ((int64_t)target != off) return -EOVERFLOW;
    off_t r = lseek(fd, target, whence);
    return r < 0 ? (int64_t)xb_hr_neg_errno(EIO) : (int64_t)r;
}

int32_t xb_hr_close(int32_t fd) {
    if (fd < 0) return 0;
    return close(fd) == 0 ? 0 : xb_hr_neg_errno(EIO);
}

int32_t xb_hr_set_cloexec(int32_t fd, int32_t on) {
    if (fd < 0) return -EBADF;
    int flags = fcntl(fd, F_GETFD);
    if (flags < 0) return xb_hr_neg_errno(EIO);
    int next = on ? (flags | FD_CLOEXEC) : (flags & ~FD_CLOEXEC);
    if (fcntl(fd, F_SETFD, next) < 0) return xb_hr_neg_errno(EIO);
    return 0;
}

int32_t xb_hr_dup(int32_t fd) {
    if (fd < 0) return -EBADF;
#if defined(F_DUPFD_CLOEXEC)
    int r = fcntl(fd, F_DUPFD_CLOEXEC, 0);
    if (r < 0) return xb_hr_neg_errno(EIO);
    return (int32_t)r;
#else
    int r = dup(fd);
    if (r < 0) return xb_hr_neg_errno(EIO);
    int32_t err = xb_hr_apply_cloexec(r);
    if (err != 0) {
        close(r);
        return err;
    }
    return (int32_t)r;
#endif
}

/* ------------------------------------------------------------------------- */
/* Process supervision, signal flags, and readiness polling.                  */
/* ------------------------------------------------------------------------- */

#define XB_HR_SIG_BIT_USR2 1
#define XB_HR_SIG_BIT_INT  2
#define XB_HR_SIG_BIT_TERM 4

#if defined(XB_HR_HAVE_LOCKFREE_ATOMIC_INT)
static atomic_int xb_hr_restart_flag = 0;
static atomic_int xb_hr_stop_flag = 0;
static atomic_int xb_hr_forward_bits = 0;

static void xb_hr_on_usr2(int sig) {
    (void)sig;
    atomic_store_explicit(&xb_hr_restart_flag, 1, memory_order_release);
}

static void xb_hr_on_term(int sig) {
    (void)sig;
    atomic_store_explicit(&xb_hr_stop_flag, 1, memory_order_release);
}

static void xb_hr_on_forward(int sig) {
    int bit = 0;
    if (sig == SIGUSR2) bit = XB_HR_SIG_BIT_USR2;
    else if (sig == SIGINT) bit = XB_HR_SIG_BIT_INT;
    else if (sig == SIGTERM) bit = XB_HR_SIG_BIT_TERM;
    if (bit != 0) {
        (void)atomic_fetch_or_explicit(&xb_hr_forward_bits, bit, memory_order_release);
    }
}

int32_t xb_hr_request_restart(void) {
    atomic_store_explicit(&xb_hr_restart_flag, 1, memory_order_release);
    return 0;
}

int32_t xb_hr_take_restart_flag(void) {
    return atomic_exchange_explicit(&xb_hr_restart_flag, 0, memory_order_acq_rel) ? 1 : 0;
}

int32_t xb_hr_take_stop_flag(void) {
    return atomic_exchange_explicit(&xb_hr_stop_flag, 0, memory_order_acq_rel) ? 1 : 0;
}

int32_t xb_hr_take_forward_signal(void) {
    int cur = atomic_load_explicit(&xb_hr_forward_bits, memory_order_relaxed);
    while (cur != 0) {
        int bit = 0;
        int sig = 0;
        if (cur & XB_HR_SIG_BIT_TERM) {
            bit = XB_HR_SIG_BIT_TERM;
            sig = SIGTERM;
        } else if (cur & XB_HR_SIG_BIT_INT) {
            bit = XB_HR_SIG_BIT_INT;
            sig = SIGINT;
        } else if (cur & XB_HR_SIG_BIT_USR2) {
            bit = XB_HR_SIG_BIT_USR2;
            sig = SIGUSR2;
        } else {
            bit = cur;
            sig = 0;
        }
        if (atomic_compare_exchange_weak_explicit(
                &xb_hr_forward_bits, &cur, cur & ~bit,
                memory_order_acq_rel, memory_order_relaxed)) {
            return (int32_t)sig;
        }
    }
    return 0;
}
#else
static volatile sig_atomic_t xb_hr_restart_flag = 0;
static volatile sig_atomic_t xb_hr_stop_flag = 0;
static volatile sig_atomic_t xb_hr_forward_bits = 0;

static void xb_hr_on_usr2(int sig) {
    (void)sig;
    xb_hr_restart_flag = 1;
}

static void xb_hr_on_term(int sig) {
    (void)sig;
    xb_hr_stop_flag = 1;
}

static void xb_hr_on_forward(int sig) {
    if (sig == SIGUSR2) xb_hr_forward_bits |= XB_HR_SIG_BIT_USR2;
    else if (sig == SIGINT) xb_hr_forward_bits |= XB_HR_SIG_BIT_INT;
    else if (sig == SIGTERM) xb_hr_forward_bits |= XB_HR_SIG_BIT_TERM;
}

static int xb_hr_block_tracked_signals(sigset_t *old_mask) {
    sigset_t mask;
    sigemptyset(&mask);
    sigaddset(&mask, SIGUSR2);
    sigaddset(&mask, SIGTERM);
    sigaddset(&mask, SIGINT);
    return sigprocmask(SIG_BLOCK, &mask, old_mask) == 0;
}

int32_t xb_hr_request_restart(void) {
    xb_hr_restart_flag = 1;
    return 0;
}

int32_t xb_hr_take_restart_flag(void) {
    sigset_t old_mask;
    int masked = xb_hr_block_tracked_signals(&old_mask);
    int32_t v = xb_hr_restart_flag ? 1 : 0;
    xb_hr_restart_flag = 0;
    if (masked) sigprocmask(SIG_SETMASK, &old_mask, NULL);
    return v;
}

int32_t xb_hr_take_stop_flag(void) {
    sigset_t old_mask;
    int masked = xb_hr_block_tracked_signals(&old_mask);
    int32_t v = xb_hr_stop_flag ? 1 : 0;
    xb_hr_stop_flag = 0;
    if (masked) sigprocmask(SIG_SETMASK, &old_mask, NULL);
    return v;
}

int32_t xb_hr_take_forward_signal(void) {
    sigset_t old_mask;
    int masked = xb_hr_block_tracked_signals(&old_mask);
    sig_atomic_t cur = xb_hr_forward_bits;
    int32_t sig = 0;
    if (cur & XB_HR_SIG_BIT_TERM) {
        xb_hr_forward_bits = cur & ~XB_HR_SIG_BIT_TERM;
        sig = (int32_t)SIGTERM;
    } else if (cur & XB_HR_SIG_BIT_INT) {
        xb_hr_forward_bits = cur & ~XB_HR_SIG_BIT_INT;
        sig = (int32_t)SIGINT;
    } else if (cur & XB_HR_SIG_BIT_USR2) {
        xb_hr_forward_bits = cur & ~XB_HR_SIG_BIT_USR2;
        sig = (int32_t)SIGUSR2;
    } else {
        xb_hr_forward_bits = 0;
    }
    if (masked) sigprocmask(SIG_SETMASK, &old_mask, NULL);
    return sig;
}
#endif

static int32_t xb_hr_set_sigaction(int sig, const struct sigaction *sa) {
    return sigaction(sig, sa, NULL) == 0 ? 0 : xb_hr_neg_errno(EINVAL);
}

int32_t xb_hr_install_worker_signals(void) {
    struct sigaction sa;
    memset(&sa, 0, sizeof(sa));
    sigemptyset(&sa.sa_mask);
    sa.sa_flags = SA_RESTART;
    sa.sa_handler = SIG_IGN;
    int32_t rc = xb_hr_set_sigaction(SIGPIPE, &sa);
    sa.sa_handler = xb_hr_on_usr2;
    int32_t r2 = xb_hr_set_sigaction(SIGUSR2, &sa);
    if (rc == 0) rc = r2;
    sa.sa_handler = xb_hr_on_term;
    r2 = xb_hr_set_sigaction(SIGTERM, &sa);
    if (rc == 0) rc = r2;
    r2 = xb_hr_set_sigaction(SIGINT, &sa);
    if (rc == 0) rc = r2;
    return rc;
}

int32_t xb_hr_install_supervisor_signals(void) {
    struct sigaction sa;
    memset(&sa, 0, sizeof(sa));
    sigemptyset(&sa.sa_mask);
    sa.sa_flags = SA_RESTART;
    sa.sa_handler = SIG_IGN;
    int32_t rc = xb_hr_set_sigaction(SIGPIPE, &sa);
    sigaddset(&sa.sa_mask, SIGTERM);
    sigaddset(&sa.sa_mask, SIGINT);
    sigaddset(&sa.sa_mask, SIGUSR2);
    sa.sa_handler = xb_hr_on_forward;
    int32_t r2 = xb_hr_set_sigaction(SIGTERM, &sa);
    if (rc == 0) rc = r2;
    r2 = xb_hr_set_sigaction(SIGINT, &sa);
    if (rc == 0) rc = r2;
    r2 = xb_hr_set_sigaction(SIGUSR2, &sa);
    if (rc == 0) rc = r2;
    return rc;
}

int32_t xb_hr_set_subreaper(void) {
#if defined(__linux__)
    return prctl(PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) == 0 ? 0 : xb_hr_neg_errno(EIO);
#else
    return 0;
#endif
}

int32_t xb_hr_getpid(void) {
    return (int32_t)getpid();
}

int32_t xb_hr_exit(int32_t code) {
    _exit(code);
    return code;
}

int32_t xb_hr_kill(int32_t pid, int32_t sig) {
    if (pid <= 0 || sig < 0) return -EINVAL;
    return kill((pid_t)pid, sig) == 0 ? 0 : xb_hr_neg_errno(EIO);
}

int32_t xb_hr_pid_alive(int32_t pid) {
    if (pid <= 0) return 0;
    if (kill((pid_t)pid, 0) == 0) return 1;
    return errno == EPERM ? 1 : 0;
}

int32_t xb_hr_sleep_ms(int32_t ms) {
    if (ms <= 0) return 0;
    struct timespec ts;
    ts.tv_sec = ms / 1000;
    ts.tv_nsec = (long)(ms % 1000) * 1000000L;
    while (nanosleep(&ts, &ts) != 0) {
        if (errno != EINTR) return xb_hr_neg_errno(EIO);
    }
    return 0;
}

int32_t xb_hr_wait_readable(int32_t fd, int32_t timeout_ms) {
    if (fd < 0) return -EINVAL;
    struct timespec start;
    memset(&start, 0, sizeof(start));
    if (timeout_ms > 0) {
        if (clock_gettime(CLOCK_MONOTONIC, &start) != 0) return xb_hr_neg_errno(EIO);
    }
    for (;;) {
        int remain = timeout_ms;
        if (timeout_ms > 0) {
            struct timespec now;
            if (clock_gettime(CLOCK_MONOTONIC, &now) != 0) return xb_hr_neg_errno(EIO);
            int64_t sec_diff = (int64_t)now.tv_sec - (int64_t)start.tv_sec;
            int64_t elapsed = 0;
            if (sec_diff > (int64_t)timeout_ms / 1000 + 1) {
                return 0;
            }
            if (sec_diff >= 0) {
                elapsed = sec_diff * 1000 +
                          ((int64_t)now.tv_nsec - (int64_t)start.tv_nsec) / 1000000;
                if (elapsed < 0) elapsed = 0;
            }
            if (elapsed >= (int64_t)timeout_ms) return 0;
            remain = (int)((int64_t)timeout_ms - elapsed);
        }
        struct pollfd pfd;
        pfd.fd = fd;
        pfd.events = POLLIN;
        pfd.revents = 0;
        int rc = poll(&pfd, 1, remain);
        if (rc > 0) {
            if (pfd.revents & POLLNVAL) return -EBADF;
            return (pfd.revents & (POLLIN | POLLHUP | POLLERR)) != 0 ? 1 : 0;
        }
        if (rc == 0) return 0;
        if (errno == EINTR) continue;
        return xb_hr_neg_errno(EIO);
    }
}

int32_t xb_hr_wait_any(int32_t *out_pid, size_t pid_len, int32_t *out_status, size_t status_len) {
    if (pid_len > 0 && !out_pid) return -EINVAL;
    if (status_len > 0 && !out_status) return -EINVAL;
    int status = 0;
    pid_t pid;
    do {
        pid = waitpid(-1, &status, WNOHANG);
    } while (pid < 0 && errno == EINTR);
    if (pid == 0) return 0;
    if (pid < 0) return xb_hr_neg_errno(EIO);
    if (out_pid && pid_len >= 1) out_pid[0] = (int32_t)pid;
    if (out_status && status_len >= 1) out_status[0] = (int32_t)status;
    return 1;
}

int32_t xb_hr_reap(int32_t pid, int32_t *out_status, size_t status_len) {
    if (pid <= 0) return -EINVAL;
    if (status_len > 0 && !out_status) return -EINVAL;
    int status = 0;
    pid_t r;
    do {
        r = waitpid((pid_t)pid, &status, 0);
    } while (r < 0 && errno == EINTR);
    if (r < 0) return xb_hr_neg_errno(EIO);
    if (out_status && status_len >= 1) out_status[0] = (int32_t)status;
    return 0;
}

static int32_t xb_hr_read_self_exe(char **out_exe) {
#if defined(__linux__)
    size_t cap = 4096;
    for (;;) {
        char *buf = (char *)malloc(cap);
        if (!buf) return -ENOMEM;
        ssize_t n = readlink("/proc/self/exe", buf, cap - 1);
        if (n < 0) {
            int32_t err = xb_hr_neg_errno(ENOENT);
            free(buf);
            return err;
        }
        if (n == 0) {
            free(buf);
            return -ENOENT;
        }
        if ((size_t)n < cap - 1) {
            buf[n] = '\0';
            *out_exe = buf;
            return 0;
        }
        free(buf);
        if (cap >= XB_HR_MAX_EXE_BYTES) return -ENAMETOOLONG;
        cap *= 2;
        if (cap > XB_HR_MAX_EXE_BYTES) cap = XB_HR_MAX_EXE_BYTES;
    }
#elif defined(__APPLE__)
    uint32_t cap = 4096;
    for (;;) {
        char *buf = (char *)malloc((size_t)cap);
        if (!buf) return -ENOMEM;
        uint32_t needed = cap;
        if (_NSGetExecutablePath(buf, &needed) == 0) {
            size_t len = strnlen(buf, (size_t)cap);
            if (len == 0) {
                free(buf);
                return -ENOENT;
            }
            if (len >= (size_t)cap) {
                free(buf);
                return -ENAMETOOLONG;
            }
            *out_exe = buf;
            return 0;
        }
        free(buf);
        if (needed <= cap || needed > XB_HR_MAX_EXE_BYTES) return -ENAMETOOLONG;
        cap = needed;
    }
#else
    (void)out_exe;
    return -ENOENT;
#endif
}

static int32_t xb_hr_read_cmdline(char **out_buf, size_t *out_len) {
    int open_flags = O_RDONLY;
#if defined(O_CLOEXEC)
    open_flags |= O_CLOEXEC;
#endif
    int cfd = open("/proc/self/cmdline", open_flags);
    if (cfd < 0) return xb_hr_neg_errno(ENOENT);
#if !defined(O_CLOEXEC)
    int32_t ce = xb_hr_apply_cloexec(cfd);
    if (ce != 0) {
        close(cfd);
        return ce;
    }
#endif
    size_t cap = 4096;
    size_t total = 0;
    char *buf = (char *)malloc(cap);
    if (!buf) {
        close(cfd);
        return -ENOMEM;
    }
    for (;;) {
        if (total == cap - 1) {
            if (cap - 1 >= XB_HR_MAX_CMDLINE_BYTES) {
                char extra = 0;
                ssize_t probe;
                do {
                    probe = read(cfd, &extra, 1);
                } while (probe < 0 && errno == EINTR);
                if (probe < 0) {
                    int32_t err = xb_hr_neg_errno(EIO);
                    close(cfd);
                    free(buf);
                    return err;
                }
                if (probe == 0) break;
                close(cfd);
                free(buf);
                return -E2BIG;
            }
            size_t next_cap = cap * 2;
            if (next_cap - 1 > XB_HR_MAX_CMDLINE_BYTES) {
                next_cap = XB_HR_MAX_CMDLINE_BYTES + 1;
            }
            char *grown = (char *)realloc(buf, next_cap);
            if (!grown) {
                close(cfd);
                free(buf);
                return -ENOMEM;
            }
            buf = grown;
            cap = next_cap;
        }
        ssize_t n = read(cfd, buf + total, (cap - 1) - total);
        if (n < 0) {
            if (errno == EINTR) continue;
            int32_t err = xb_hr_neg_errno(EIO);
            close(cfd);
            free(buf);
            return err;
        }
        if (n == 0) break;
        total += (size_t)n;
    }
    close(cfd);
    if (total == 0) {
        free(buf);
        return -EIO;
    }
    buf[total] = '\0';
    *out_buf = buf;
    *out_len = total;
    return 0;
}

static void xb_hr_close_other_fds(int keep_fd, long maxfd) {
#if defined(__linux__) && defined(SYS_close_range)
    int ok = 1;
    if (keep_fd < 3) {
        if (syscall(SYS_close_range, 3U, ~0U, 0U) != 0) ok = 0;
    } else {
        if (keep_fd > 3) {
            if (syscall(SYS_close_range, 3U, (unsigned int)(keep_fd - 1), 0U) != 0) ok = 0;
        }
        if (ok && (unsigned int)keep_fd < ~0U) {
            if (syscall(SYS_close_range, (unsigned int)keep_fd + 1U, ~0U, 0U) != 0) ok = 0;
        }
    }
    if (ok) return;
#endif
    for (int fd = 3; fd < (int)maxfd; fd++) {
        if (fd != keep_fd) close(fd);
    }
}

static int32_t xb_hr_spawn_impl(int32_t sock_fd, int32_t strip_supervised,
                                int32_t *out_pid, size_t pid_len) {
    if (out_pid == NULL || pid_len < 1) return -EINVAL;
    out_pid[0] = 0;
    if (sock_fd < -1) return -EINVAL;
    if (sock_fd >= 0 && fcntl(sock_fd, F_GETFD) < 0) return xb_hr_neg_errno(EBADF);

    char *exe = NULL;
    int32_t err = xb_hr_read_self_exe(&exe);
    if (err != 0) return err;

    char *cmdbuf = NULL;
    size_t cmd_len = 0;
    err = xb_hr_read_cmdline(&cmdbuf, &cmd_len);
    if (err != 0) {
        free(exe);
        return err;
    }

    size_t argv_cap = 64;
    size_t argc = 0;
    char **argv = (char **)malloc(argv_cap * sizeof(char *));
    if (!argv) {
        free(cmdbuf);
        free(exe);
        return -ENOMEM;
    }
    for (size_t i = 0; i < cmd_len; ) {
        char *arg = &cmdbuf[i];
        while (i < cmd_len && cmdbuf[i] != '\0') i++;
        if (i < cmd_len && cmdbuf[i] == '\0') i++;
        if (strip_supervised && strcmp(arg, "--supervised") == 0) continue;
        if (strcmp(arg, "--hot-standby") == 0) {
            while (i < cmd_len && cmdbuf[i] != '\0') i++;
            if (i < cmd_len && cmdbuf[i] == '\0') i++;
            continue;
        }
        if (strncmp(arg, "--hot-standby=", 14) == 0) continue;
        if (argc >= XB_HR_MAX_ARGC) {
            free(argv);
            free(cmdbuf);
            free(exe);
            return -E2BIG;
        }
        if (argc + 2 >= argv_cap) {
            if (argv_cap > SIZE_MAX / (2 * sizeof(char *))) {
                free(argv);
                free(cmdbuf);
                free(exe);
                return -ENOMEM;
            }
            size_t next_cap = argv_cap * 2;
            char **grown = (char **)realloc(argv, next_cap * sizeof(char *));
            if (!grown) {
                free(argv);
                free(cmdbuf);
                free(exe);
                return -ENOMEM;
            }
            argv = grown;
            argv_cap = next_cap;
        }
        argv[argc++] = arg;
    }
    if (argc == 0) {
        free(argv);
        free(cmdbuf);
        free(exe);
        return -EINVAL;
    }
    char standby_arg[64];
    if (sock_fd >= 0) {
        int slen = snprintf(standby_arg, sizeof(standby_arg), "--hot-standby=%d", (int)sock_fd);
        if (slen < 0 || (size_t)slen >= sizeof(standby_arg)) {
            free(argv);
            free(cmdbuf);
            free(exe);
            return -EINVAL;
        }
        argv[argc++] = standby_arg;
    }
    argv[argc] = NULL;

    struct sigaction dfl;
    memset(&dfl, 0, sizeof(dfl));
    sigemptyset(&dfl.sa_mask);
    dfl.sa_handler = SIG_DFL;

    long maxfd = sysconf(_SC_OPEN_MAX);
    if (maxfd < 0 || maxfd > 65536) maxfd = 65536;

    pid_t pid = fork();
    if (pid < 0) {
        err = xb_hr_neg_errno(EAGAIN);
        free(argv);
        free(cmdbuf);
        free(exe);
        return err;
    }
    if (pid == 0) {
        sigaction(SIGUSR2, &dfl, NULL);
        sigaction(SIGTERM, &dfl, NULL);
        sigaction(SIGINT, &dfl, NULL);
        sigaction(SIGPIPE, &dfl, NULL);
        if (sock_fd >= 0) {
            int sflags = fcntl(sock_fd, F_GETFD);
            if (sflags < 0) _exit(127);
            if ((sflags & FD_CLOEXEC) != 0 &&
                fcntl(sock_fd, F_SETFD, sflags & ~FD_CLOEXEC) < 0) {
                _exit(127);
            }
        }
        xb_hr_close_other_fds(sock_fd, maxfd);
        execv(exe, argv);
        _exit(127);
    }
    free(argv);
    free(cmdbuf);
    free(exe);
    out_pid[0] = (int32_t)pid;
    return 0;
}

int32_t xb_hr_spawn_worker(int32_t sock_fd, int32_t strip_supervised,
                           int32_t *out_pid, size_t pid_len) {
    return xb_hr_spawn_impl(sock_fd, strip_supervised, out_pid, pid_len);
}
#endif
