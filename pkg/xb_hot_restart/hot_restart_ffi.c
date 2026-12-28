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
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>
#if defined(__linux__)
#include <sys/mman.h>
#endif

#define XB_HR_MAX_FDS 200

int32_t xb_hr_socketpair(int32_t *sv, size_t sv_len) {
    if (!sv || sv_len < 2) return -EINVAL;
    int fds[2];
    if (socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, fds) != 0) return -errno;
    sv[0] = fds[0];
    sv[1] = fds[1];
    return 0;
}

int64_t xb_hr_send_fds(int32_t sock, const uint8_t *data, size_t data_len,
                       const int32_t *fds, size_t nfds) {
    if (nfds > XB_HR_MAX_FDS) return -EINVAL;
    struct iovec iov;
    iov.iov_base = (void *)data;
    iov.iov_len = data_len;
    struct msghdr msg;
    memset(&msg, 0, sizeof(msg));
    msg.msg_iov = &iov;
    msg.msg_iovlen = 1;
    char cbuf[CMSG_SPACE(XB_HR_MAX_FDS * sizeof(int))];
    if (nfds > 0) {
        memset(cbuf, 0, sizeof(cbuf));
        msg.msg_control = cbuf;
        msg.msg_controllen = CMSG_SPACE(nfds * sizeof(int));
        struct cmsghdr *c = CMSG_FIRSTHDR(&msg);
        if (!c) return -EINVAL;
        c->cmsg_level = SOL_SOCKET;
        c->cmsg_type = SCM_RIGHTS;
        c->cmsg_len = CMSG_LEN(nfds * sizeof(int));
        memcpy(CMSG_DATA(c), fds, nfds * sizeof(int));
    }
    ssize_t n;
    do {
        n = sendmsg(sock, &msg, MSG_NOSIGNAL);
    } while (n < 0 && errno == EINTR);
    if (n < 0) return -errno;
    return (int64_t)n;
}

/* Returns (bytes_read << 16) | received_fd_count, or -errno. */
int64_t xb_hr_recv_fds(int32_t sock, uint8_t *buf, size_t len,
                       int32_t *fds, size_t max_fds) {
    struct iovec iov;
    iov.iov_base = buf;
    iov.iov_len = len;
    struct msghdr msg;
    memset(&msg, 0, sizeof(msg));
    msg.msg_iov = &iov;
    msg.msg_iovlen = 1;
    char cbuf[CMSG_SPACE(253 * sizeof(int))];
    if (max_fds > 0) {
        memset(cbuf, 0, sizeof(cbuf));
        msg.msg_control = cbuf;
        msg.msg_controllen = sizeof(cbuf);
    }
    ssize_t n;
    do {
        n = recvmsg(sock, &msg, MSG_CMSG_CLOEXEC);
    } while (n < 0 && errno == EINTR);
    if (n < 0) return -errno;
    int32_t got = 0;
    if (max_fds > 0) {
        for (struct cmsghdr *c = CMSG_FIRSTHDR(&msg); c; c = CMSG_NXTHDR(&msg, c)) {
            if (c->cmsg_level == SOL_SOCKET && c->cmsg_type == SCM_RIGHTS) {
                size_t bytes = c->cmsg_len - CMSG_LEN(0);
                size_t count = bytes / sizeof(int);
                int *p = (int *)CMSG_DATA(c);
                for (size_t i = 0; i < count; i++) {
                    if ((size_t)got < max_fds) {
                        fds[got++] = p[i];
                    } else {
                        close(p[i]);
                    }
                }
            }
        }
    }
    if (msg.msg_flags & MSG_CTRUNC) {
        for (int32_t i = 0; i < got; i++) close(fds[i]);
        return -EMSGSIZE;
    }
    return (int64_t)(((int64_t)n << 16) | (int64_t)got);
}

int64_t xb_hr_write_all(int32_t fd, const uint8_t *data, size_t len) {
    size_t done = 0;
    while (done < len) {
        ssize_t n = write(fd, data + done, len - done);
        if (n < 0) {
            if (errno == EINTR) continue;
            return -errno;
        }
        if (n == 0) return -EIO;
        done += (size_t)n;
    }
    return (int64_t)done;
}

int64_t xb_hr_read_exact(int32_t fd, uint8_t *buf, size_t len) {
    size_t done = 0;
    while (done < len) {
        ssize_t n = read(fd, buf + done, len - done);
        if (n < 0) {
            if (errno == EINTR) continue;
            return -errno;
        }
        if (n == 0) break;
        done += (size_t)n;
    }
    return (int64_t)done;
}

int32_t xb_hr_memfd_create(const char *name) {
#if defined(__linux__)
    int fd = memfd_create((name && name[0]) ? name : "xbeichen-handoff", MFD_CLOEXEC);
    return fd < 0 ? -errno : fd;
#else
    char tmpl[] = "/tmp/xbeichen-handoff.XXXXXX";
    int fd = mkstemp(tmpl);
    if (fd < 0) return -errno;
    unlink(tmpl);
    fcntl(fd, F_SETFD, FD_CLOEXEC);
    return fd;
#endif
}

int64_t xb_hr_lseek(int32_t fd, int64_t off, int32_t whence) {
    off_t r = lseek(fd, (off_t)off, whence);
    return r < 0 ? -errno : (int64_t)r;
}

int32_t xb_hr_close(int32_t fd) {
    if (fd < 0) return 0;
    return close(fd) == 0 ? 0 : -errno;
}

int32_t xb_hr_set_cloexec(int32_t fd, int32_t on) {
    int flags = fcntl(fd, F_GETFD);
    if (flags < 0) return -errno;
    int next = on ? (flags | FD_CLOEXEC) : (flags & ~FD_CLOEXEC);
    if (fcntl(fd, F_SETFD, next) < 0) return -errno;
    return 0;
}

int32_t xb_hr_dup(int32_t fd) {
    int r = dup(fd);
    if (r < 0) return -errno;
    fcntl(r, F_SETFD, FD_CLOEXEC);
    return r;
}

/* ------------------------------------------------------------------------- */
/* Process supervision, signal flags, and readiness polling.                  */
/* ------------------------------------------------------------------------- */

#include <signal.h>
#include <stdio.h>
#include <sys/wait.h>
#include <sys/types.h>
#include <poll.h>
#include <time.h>
#if defined(__linux__) || defined(__linux__)
#include <sys/prctl.h>
#endif
#if defined(__APPLE__)
#include <mach-o/dyld.h>
#endif

static volatile sig_atomic_t xb_hr_restart_flag = 0;
static volatile sig_atomic_t xb_hr_stop_flag = 0;
static volatile sig_atomic_t xb_hr_forward_signal = 0;

static void xb_hr_on_usr2(int sig) {
    (void)sig;
    xb_hr_restart_flag = 1;
}

static void xb_hr_on_term(int sig) {
    (void)sig;
    xb_hr_stop_flag = 1;
}

static void xb_hr_on_forward(int sig) {
    xb_hr_forward_signal = sig;
}

int32_t xb_hr_install_worker_signals(void) {
    struct sigaction sa;
    memset(&sa, 0, sizeof(sa));
    sigemptyset(&sa.sa_mask);
    sa.sa_flags = SA_RESTART;
    sa.sa_handler = SIG_IGN;
    sigaction(SIGPIPE, &sa, NULL);
    sa.sa_handler = xb_hr_on_usr2;
    sigaction(SIGUSR2, &sa, NULL);
    sa.sa_handler = xb_hr_on_term;
    sigaction(SIGTERM, &sa, NULL);
    sigaction(SIGINT, &sa, NULL);
    return 0;
}

int32_t xb_hr_install_supervisor_signals(void) {
    struct sigaction sa;
    memset(&sa, 0, sizeof(sa));
    sigemptyset(&sa.sa_mask);
    sa.sa_flags = SA_RESTART;
    sa.sa_handler = SIG_IGN;
    sigaction(SIGPIPE, &sa, NULL);
    sa.sa_handler = xb_hr_on_forward;
    sigaction(SIGTERM, &sa, NULL);
    sigaction(SIGINT, &sa, NULL);
    sigaction(SIGUSR2, &sa, NULL);
    return 0;
}

int32_t xb_hr_request_restart(void) {
    xb_hr_restart_flag = 1;
    return 0;
}

int32_t xb_hr_take_restart_flag(void) {
    int32_t v = xb_hr_restart_flag ? 1 : 0;
    xb_hr_restart_flag = 0;
    return v;
}

int32_t xb_hr_take_stop_flag(void) {
    int32_t v = xb_hr_stop_flag ? 1 : 0;
    xb_hr_stop_flag = 0;
    return v;
}

int32_t xb_hr_take_forward_signal(void) {
    int32_t v = (int32_t)xb_hr_forward_signal;
    xb_hr_forward_signal = 0;
    return v;
}

int32_t xb_hr_set_subreaper(void) {
#if defined(__linux__)
    return prctl(PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) == 0 ? 0 : -errno;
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
    if (pid <= 0) return -EINVAL;
    return kill((pid_t)pid, sig) == 0 ? 0 : -errno;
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
        if (errno != EINTR) return -errno;
    }
    return 0;
}

int32_t xb_hr_wait_readable(int32_t fd, int32_t timeout_ms) {
    if (fd < 0) return -EINVAL;
    struct timespec start;
    clock_gettime(CLOCK_MONOTONIC, &start);
    for (;;) {
        int remain = timeout_ms;
        if (timeout_ms > 0) {
            struct timespec now;
            clock_gettime(CLOCK_MONOTONIC, &now);
            long elapsed = (now.tv_sec - start.tv_sec) * 1000L +
                           (now.tv_nsec - start.tv_nsec) / 1000000L;
            if (elapsed >= timeout_ms) return 0;
            remain = (int)(timeout_ms - elapsed);
        }
        struct pollfd pfd;
        pfd.fd = fd;
        pfd.events = POLLIN;
        pfd.revents = 0;
        int rc = poll(&pfd, 1, remain);
        if (rc > 0) {
            return (pfd.revents & (POLLIN | POLLHUP | POLLERR)) != 0 ? 1 : 0;
        }
        if (rc == 0) return 0;
        if (errno == EINTR) continue;
        return -errno;
    }
}

int32_t xb_hr_wait_any(int32_t *out_pid, size_t pid_len, int32_t *out_status, size_t status_len) {
    int status = 0;
    pid_t pid;
    do {
        pid = waitpid(-1, &status, WNOHANG);
    } while (pid < 0 && errno == EINTR);
    if (pid == 0) return 0;
    if (pid < 0) return -errno;
    if (out_pid && pid_len >= 1) out_pid[0] = (int32_t)pid;
    if (out_status && status_len >= 1) out_status[0] = (int32_t)status;
    return 1;
}

int32_t xb_hr_reap(int32_t pid, int32_t *out_status, size_t status_len) {
    if (pid <= 0) return -EINVAL;
    int status = 0;
    pid_t r;
    do {
        r = waitpid((pid_t)pid, &status, 0);
    } while (r < 0 && errno == EINTR);
    if (r < 0) return -errno;
    if (out_status && status_len >= 1) out_status[0] = (int32_t)status;
    return 0;
}

static int32_t xb_hr_spawn_impl(int32_t sock_fd, int32_t strip_supervised,
                                int32_t *out_pid, size_t pid_len) {
    if (out_pid == NULL || pid_len < 1) return -EINVAL;
    char exe[4096];
    ssize_t exe_len = -1;
#if defined(__linux__)
    exe_len = readlink("/proc/self/exe", exe, sizeof(exe) - 1);
#elif defined(__APPLE__)
    uint32_t cap = (uint32_t)sizeof(exe);
    if (_NSGetExecutablePath(exe, &cap) == 0) exe_len = (ssize_t)strlen(exe);
#endif
    if (exe_len <= 0) return -ENOENT;
    exe[exe_len] = '\0';

    char cmdbuf[65536];
    int cfd = open("/proc/self/cmdline", O_RDONLY);
    if (cfd < 0) return -errno;
    ssize_t n = read(cfd, cmdbuf, sizeof(cmdbuf) - 1);
    close(cfd);
    if (n <= 0) return -EIO;
    cmdbuf[n] = '\0';

    char *argv[260];
    int argc = 0;
    for (ssize_t i = 0; i < n && argc < 250; ) {
        if (cmdbuf[i] == '\0') { i++; continue; }
        char *arg = &cmdbuf[i];
        while (i < n && cmdbuf[i] != '\0') i++;
        if (strip_supervised && strcmp(arg, "--supervised") == 0) continue;
        if (strcmp(arg, "--hot-standby") == 0) {
            if (i < n && cmdbuf[i] == '\0') i++;
            while (i < n && cmdbuf[i] == '\0') i++;
            if (i < n) { while (i < n && cmdbuf[i] != '\0') i++; }
            continue;
        }
        if (strncmp(arg, "--hot-standby=", 14) == 0) continue;
        argv[argc++] = arg;
    }
    char standby_arg[64];
    if (sock_fd >= 0) {
        snprintf(standby_arg, sizeof(standby_arg), "--hot-standby=%d", (int)sock_fd);
        argv[argc++] = standby_arg;
    }
    argv[argc] = NULL;

    pid_t pid = fork();
    if (pid < 0) return -errno;
    if (pid == 0) {
        signal(SIGUSR2, SIG_DFL);
        signal(SIGTERM, SIG_DFL);
        signal(SIGINT, SIG_DFL);
        signal(SIGPIPE, SIG_DFL);
        long maxfd = sysconf(_SC_OPEN_MAX);
        if (maxfd < 0 || maxfd > 65536) maxfd = 65536;
        if (sock_fd > 2) fcntl(sock_fd, F_SETFD, 0);
        for (int fd = 3; fd < (int)maxfd; fd++) {
            if (fd != sock_fd) close(fd);
        }
        execv(exe, argv);
        _exit(127);
    }
    out_pid[0] = (int32_t)pid;
    return 0;
}

int32_t xb_hr_spawn_worker(int32_t sock_fd, int32_t strip_supervised,
                           int32_t *out_pid, size_t pid_len) {
    return xb_hr_spawn_impl(sock_fd, strip_supervised, out_pid, pid_len);
}
#endif
