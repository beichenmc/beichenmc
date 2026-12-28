/*
 * xb_login_db.inc — generic MariaDB Connector/C shim loaded at runtime via
 * dlopen("libmariadb.so.3").  No build-time MariaDB headers or link libs.
 *
 * Included by pkg/xb_ossl/c_shim/xb_ossl.c (uses <stdatomic.h>, <stdint.h>,
 * <stdio.h>, <stdlib.h>, <string.h>, <strings.h>, <time.h>, OPENSSL_cleanse,
 * CRYPTO_memcmp, and EVP_Digest/EVP_sha256 already in scope).
 *
 * Exposes a single FFI entry point:
 *   int64_t xb_login_sql(const uint8_t *dsn, size_t dsn_len,
 *                        const uint8_t *sql, size_t sql_len,
 *                        uint8_t *out, size_t cap);
 *
 * Return value:
 *   >= 0  bytes written to `out`
 *   -1    invalid arguments, DSN parse error, or malformed SQL framing
 *   -2    libmariadb.so.3 unavailable or missing required symbol
 *   -3    connection failure
 *   -4    SQL execution failure (transaction rolled back if open)
 *   -5    output buffer too small
 *   -6    result exceeds row/column/cell bounds
 *   -7    unclosed transaction (rolled back) or internal failure
 *
 * Output binary format (little-endian):
 *   [0..4]   u32 row_count      (last result-producing statement)
 *   [4..8]   u32 col_count
 *   [8..16]  u64 affected_rows  (last non-result statement, else 0)
 *   Followed by row_count * col_count cells:
 *     0xFFFFFFFFu32             for SQL NULL
 *     u32 len + len raw bytes   for non-NULL value
 *
 * No DSNs, credentials, SQL text, or server errors are ever logged or echoed.
 */

#ifndef _WIN32
#include <dlfcn.h>
#endif

#define XB_LOGIN_MAX_DSN 2048u
#define XB_LOGIN_MAX_SQL 65536u
#define XB_LOGIN_MAX_OUT (1024u * 1024u)
#define XB_LOGIN_MAX_ROWS 4096u
#define XB_LOGIN_MAX_COLS 64u
#define XB_LOGIN_MAX_CELL (1024u * 1024u)
#define XB_LOGIN_MAX_STMTS 64u
#define XB_LOGIN_POOL_SLOTS 4u
#define XB_LOGIN_PING_IDLE_MS 2000u

/* MariaDB Connector/C enum mysql_option values (ABI from mysql.h) */
#define XB_MYSQL_OPT_CONNECT_TIMEOUT 0
#define XB_MYSQL_SET_CHARSET_NAME 7
#define XB_MYSQL_OPT_LOCAL_INFILE 8
#define XB_MYSQL_OPT_PROTOCOL 9
#define XB_MYSQL_OPT_READ_TIMEOUT 11
#define XB_MYSQL_OPT_WRITE_TIMEOUT 12
#define XB_MYSQL_OPT_RECONNECT 20
#define XB_MYSQL_OPT_SSL_VERIFY_SERVER_CERT 21
#define XB_MYSQL_OPT_SSL_CA 27
#define XB_MYSQL_OPT_SSL_ENFORCE 38

#define XB_MYSQL_PROTOCOL_TCP 1u
#define XB_MYSQL_PROTOCOL_SOCKET 2u

#define XB_MYSQL_CR_SERVER_GONE_ERROR 2006u
#define XB_MYSQL_CR_SERVER_LOST 2013u
#define XB_MYSQL_CR_SERVER_LOST_EXTENDED 2055u

typedef struct st_mysql XbMySql;
typedef struct st_mysql_res XbMySqlRes;
typedef char **XbMySqlRow;
typedef unsigned long long XbMyU64;
typedef char XbMyBool;

typedef struct XbMariaApi {
    void *dl;
    int ready;
    XbMySql *(*init)(XbMySql *);
    int (*options)(XbMySql *, int, const void *);
    XbMySql *(*real_connect)(XbMySql *, const char *, const char *, const char *,
                             const char *, unsigned int, const char *, unsigned long);
    void (*close_conn)(XbMySql *);
    int (*set_character_set)(XbMySql *, const char *);
    int (*real_query)(XbMySql *, const char *, unsigned long);
    XbMySqlRes *(*store_result)(XbMySql *);
    unsigned int (*num_fields)(XbMySqlRes *);
    XbMySqlRow (*fetch_row)(XbMySqlRes *);
    unsigned long *(*fetch_lengths)(XbMySqlRes *);
    void (*free_result)(XbMySqlRes *);
    XbMyBool (*rollback)(XbMySql *);
    XbMyBool (*autocommit)(XbMySql *, XbMyBool);
    unsigned int (*err_no)(XbMySql *);
    unsigned int (*field_count)(XbMySql *);
    XbMyU64 (*affected_rows)(XbMySql *);
    int (*ping)(XbMySql *);
    int (*server_init)(int, char **, char **);
} XbMariaApi;

typedef struct XbLoginConnSlot {
    XbMySql *conn;
    uint8_t dsn_hash[32];
    uint64_t last_used_ms;
    uint8_t used;
} XbLoginConnSlot;

typedef enum XbLoginSslMode {
    XB_LOGIN_SSL_DEFAULT = 0,
    XB_LOGIN_SSL_DISABLED = 1,
    XB_LOGIN_SSL_PREFERRED = 2,
    XB_LOGIN_SSL_REQUIRED = 3,
    XB_LOGIN_SSL_VERIFY_CA = 4,
    XB_LOGIN_SSL_VERIFY_IDENTITY = 5
} XbLoginSslMode;

typedef struct XbLoginDsn {
    char host[256];
    char user[256];
    char pass[512];
    char db[256];
    char socket_path[512];
    char ssl_ca[512];
    unsigned int port;
    XbLoginSslMode ssl_mode;
} XbLoginDsn;

typedef struct XbSqlSlice {
    const char *ptr;
    size_t len;
} XbSqlSlice;

static atomic_flag xb_maria_lock = ATOMIC_FLAG_INIT;
static XbMariaApi xb_maria = {0};

static atomic_flag xb_login_pool_lock = ATOMIC_FLAG_INIT;
static XbLoginConnSlot xb_login_pool[XB_LOGIN_POOL_SLOTS] = {0};

static uint64_t xb_login_now_ms(void) {
    return xb_now_ms();
}

static void *xb_login_dl_open_safe(const wchar_t *win_name, const char *posix_name) {
#ifdef _WIN32
    (void)posix_name;
    return (void *)LoadLibraryExW(
        win_name, NULL,
        LOAD_LIBRARY_SEARCH_APPLICATION_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32);
#else
    (void)win_name;
    return dlopen(posix_name, RTLD_NOW | RTLD_LOCAL);
#endif
}

static void *xb_login_dl_sym(void *dl, const char *sym) {
#ifdef _WIN32
    return (void *)GetProcAddress((HMODULE)dl, sym);
#else
    return dlsym(dl, sym);
#endif
}

static void xb_login_dl_close(void *dl) {
#ifdef _WIN32
    (void)FreeLibrary((HMODULE)dl);
#else
    (void)dlclose(dl);
#endif
}

static void xb_login_lock(atomic_flag *flag) {
    while (atomic_flag_test_and_set_explicit(flag, memory_order_acquire)) {
    }
}

static void xb_login_unlock(atomic_flag *flag) {
    atomic_flag_clear_explicit(flag, memory_order_release);
}

static int xb_maria_load(void) {
    int ok = 0;
    xb_login_lock(&xb_maria_lock);
    if (xb_maria.ready == 1) {
        xb_login_unlock(&xb_maria_lock);
        return 1;
    }
    if (xb_maria.ready == -1) {
        xb_login_unlock(&xb_maria_lock);
        return 0;
    }

    void *dl = xb_login_dl_open_safe(L"libmariadb.dll", "libmariadb.so.3");
    if (!dl) {
        xb_maria.ready = -1;
        xb_login_unlock(&xb_maria_lock);
        return 0;
    }

    XbMariaApi api;
    memset(&api, 0, sizeof(api));
    api.dl = dl;
    api.init = (XbMySql *(*)(XbMySql *))xb_login_dl_sym(dl, "mysql_init");
    api.options = (int (*)(XbMySql *, int, const void *))xb_login_dl_sym(dl, "mysql_options");
    api.real_connect = (XbMySql *(*)(XbMySql *, const char *, const char *, const char *,
                                     const char *, unsigned int, const char *, unsigned long))
        xb_login_dl_sym(dl, "mysql_real_connect");
    api.close_conn = (void (*)(XbMySql *))xb_login_dl_sym(dl, "mysql_close");
    api.set_character_set = (int (*)(XbMySql *, const char *))xb_login_dl_sym(dl, "mysql_set_character_set");
    api.real_query = (int (*)(XbMySql *, const char *, unsigned long))xb_login_dl_sym(dl, "mysql_real_query");
    api.store_result = (XbMySqlRes *(*)(XbMySql *))xb_login_dl_sym(dl, "mysql_store_result");
    api.num_fields = (unsigned int (*)(XbMySqlRes *))xb_login_dl_sym(dl, "mysql_num_fields");
    api.fetch_row = (XbMySqlRow (*)(XbMySqlRes *))xb_login_dl_sym(dl, "mysql_fetch_row");
    api.fetch_lengths = (unsigned long *(*)(XbMySqlRes *))xb_login_dl_sym(dl, "mysql_fetch_lengths");
    api.free_result = (void (*)(XbMySqlRes *))xb_login_dl_sym(dl, "mysql_free_result");
    api.rollback = (XbMyBool (*)(XbMySql *))xb_login_dl_sym(dl, "mysql_rollback");
    api.autocommit = (XbMyBool (*)(XbMySql *, XbMyBool))xb_login_dl_sym(dl, "mysql_autocommit");
    api.err_no = (unsigned int (*)(XbMySql *))xb_login_dl_sym(dl, "mysql_errno");
    api.field_count = (unsigned int (*)(XbMySql *))xb_login_dl_sym(dl, "mysql_field_count");
    api.affected_rows = (XbMyU64 (*)(XbMySql *))xb_login_dl_sym(dl, "mysql_affected_rows");
    api.ping = (int (*)(XbMySql *))xb_login_dl_sym(dl, "mysql_ping");
    api.server_init = (int (*)(int, char **, char **))xb_login_dl_sym(dl, "mysql_server_init");

    if (!api.init || !api.options || !api.real_connect || !api.close_conn ||
        !api.set_character_set || !api.real_query || !api.store_result ||
        !api.num_fields || !api.fetch_row || !api.fetch_lengths ||
        !api.free_result || !api.rollback || !api.autocommit ||
        !api.err_no || !api.field_count || !api.affected_rows || !api.ping) {
        /* Keep handle unreferenced on permanent failure; do not retry every call. */
        xb_login_dl_close(dl);
        xb_maria.ready = -1;
        xb_login_unlock(&xb_maria_lock);
        return 0;
    }

    if (api.server_init) {
        (void)api.server_init(0, NULL, NULL);
    }
    api.ready = 1;
    xb_maria = api;
    ok = 1;
    xb_login_unlock(&xb_maria_lock);
    return ok;
}

static int xb_login_hex_val(char c) {
    if (c >= '0' && c <= '9') return (int)(c - '0');
    if (c >= 'a' && c <= 'f') return 10 + (int)(c - 'a');
    if (c >= 'A' && c <= 'F') return 10 + (int)(c - 'A');
    return -1;
}

static int xb_login_percent_decode(const char *src, size_t len, char *dst, size_t cap) {
    if (!dst || cap == 0) return -1;
    size_t out = 0;
    for (size_t i = 0; i < len; i++) {
        unsigned char c = (unsigned char)src[i];
        if (c == '%') {
            if (i + 2 >= len) return -1;
            int hi = xb_login_hex_val(src[i + 1]);
            int lo = xb_login_hex_val(src[i + 2]);
            if (hi < 0 || lo < 0) return -1;
            c = (unsigned char)((hi << 4) | lo);
            i += 2;
        }
        if (c == 0u || out + 1u >= cap) return -1;
        dst[out++] = (char)c;
    }
    dst[out] = '\0';
    return 0;
}

static int xb_login_slice_eq_ci(const char *a, size_t alen, const char *b) {
    size_t blen = strlen(b);
    if (alen != blen) return 0;
    return strncasecmp(a, b, alen) == 0;
}

static int xb_login_parse_port(const char *s, size_t len, unsigned int *out_port) {
    if (len == 0 || len > 5) return -1;
    unsigned int v = 0;
    for (size_t i = 0; i < len; i++) {
        if (s[i] < '0' || s[i] > '9') return -1;
        v = v * 10u + (unsigned int)(s[i] - '0');
    }
    if (v == 0 || v > 65535u) return -1;
    *out_port = v;
    return 0;
}

static int xb_login_parse_query(const char *q, size_t qlen, XbLoginDsn *out) {
    size_t pos = 0;
    while (pos < qlen) {
        size_t amp = pos;
        while (amp < qlen && q[amp] != '&') amp++;
        size_t seg_len = amp - pos;
        if (seg_len > 0) {
            const char *seg = q + pos;
            size_t eq = 0;
            while (eq < seg_len && seg[eq] != '=') eq++;
            if (eq == 0 || eq >= seg_len) return -1;
            const char *k = seg;
            size_t klen = eq;
            const char *v = seg + eq + 1;
            size_t vlen = seg_len - eq - 1;
            if (xb_login_slice_eq_ci(k, klen, "socket")) {
                if (xb_login_percent_decode(v, vlen, out->socket_path, sizeof(out->socket_path)) != 0) {
                    return -1;
                }
            } else if (xb_login_slice_eq_ci(k, klen, "ssl-ca")) {
                if (xb_login_percent_decode(v, vlen, out->ssl_ca, sizeof(out->ssl_ca)) != 0) {
                    return -1;
                }
            } else if (xb_login_slice_eq_ci(k, klen, "ssl-mode")) {
                char mode[32];
                if (xb_login_percent_decode(v, vlen, mode, sizeof(mode)) != 0) return -1;
                if (strcasecmp(mode, "disabled") == 0) {
                    out->ssl_mode = XB_LOGIN_SSL_DISABLED;
                } else if (strcasecmp(mode, "preferred") == 0) {
                    out->ssl_mode = XB_LOGIN_SSL_PREFERRED;
                } else if (strcasecmp(mode, "required") == 0) {
                    out->ssl_mode = XB_LOGIN_SSL_REQUIRED;
                } else if (strcasecmp(mode, "verify_ca") == 0) {
                    out->ssl_mode = XB_LOGIN_SSL_VERIFY_CA;
                } else if (strcasecmp(mode, "verify_identity") == 0) {
                    out->ssl_mode = XB_LOGIN_SSL_VERIFY_IDENTITY;
                } else {
                    return -1;
                }
            } else {
                /* Reject unknown query params instead of silently ignoring security flags. */
                return -1;
            }
        }
        pos = (amp < qlen) ? (amp + 1) : qlen;
    }
    return 0;
}

static int xb_login_parse_dsn(const char *dsn, size_t len, XbLoginDsn *out) {
    if (!dsn || !out || len == 0 || len > XB_LOGIN_MAX_DSN) return -1;
    memset(out, 0, sizeof(*out));
    out->port = 3306u;

    for (size_t i = 0; i < len; i++) {
        unsigned char c = (unsigned char)dsn[i];
        if (c == 0u || c < 0x20u || c == 0x7fu) return -1;
    }

    const char *rest = NULL;
    size_t rest_len = 0;
    if (len > 8 && strncasecmp(dsn, "mysql://", 8) == 0) {
        rest = dsn + 8;
        rest_len = len - 8;
    } else if (len > 10 && strncasecmp(dsn, "mariadb://", 10) == 0) {
        rest = dsn + 10;
        rest_len = len - 10;
    } else {
        return -1;
    }

    size_t qpos = rest_len;
    for (size_t i = 0; i < rest_len; i++) {
        if (rest[i] == '?') {
            qpos = i;
            break;
        }
    }
    if (qpos < rest_len) {
        if (xb_login_parse_query(rest + qpos + 1, rest_len - qpos - 1, out) != 0) {
            return -1;
        }
    }

    size_t main_len = qpos;
    size_t slash = main_len;
    for (size_t i = 0; i < main_len; i++) {
        if (rest[i] == '/') {
            slash = i;
            break;
        }
    }
    if (slash < main_len) {
        const char *db = rest + slash + 1;
        size_t dblen = main_len - slash - 1;
        if (dblen > 0) {
            if (xb_login_percent_decode(db, dblen, out->db, sizeof(out->db)) != 0) return -1;
        }
    }

    const char *auth_host = rest;
    size_t ah_len = slash;
    size_t at = ah_len;
    /* Use the LAST '@' so unencoded '@' in passwords does not split host early. */
    for (size_t i = ah_len; i > 0; i--) {
        if (auth_host[i - 1] == '@') {
            at = i - 1;
            break;
        }
    }

    const char *hostport = auth_host;
    size_t hp_len = ah_len;
    if (at < ah_len) {
        const char *cred = auth_host;
        size_t cred_len = at;
        size_t colon = cred_len;
        for (size_t i = 0; i < cred_len; i++) {
            if (cred[i] == ':') {
                colon = i;
                break;
            }
        }
        if (colon == 0) return -1;
        if (xb_login_percent_decode(cred, colon, out->user, sizeof(out->user)) != 0) return -1;
        if (colon < cred_len) {
            if (xb_login_percent_decode(cred + colon + 1, cred_len - colon - 1,
                                        out->pass, sizeof(out->pass)) != 0) {
                return -1;
            }
        }
        hostport = auth_host + at + 1;
        hp_len = ah_len - at - 1;
    }

    if (hp_len > 0) {
        if (hostport[0] == '[') {
            size_t close_br = 0;
            for (size_t i = 1; i < hp_len; i++) {
                if (hostport[i] == ']') {
                    close_br = i;
                    break;
                }
            }
            if (close_br <= 1) return -1;
            if (xb_login_percent_decode(hostport + 1, close_br - 1, out->host, sizeof(out->host)) != 0) {
                return -1;
            }
            if (close_br + 1 < hp_len) {
                if (hostport[close_br + 1] != ':') return -1;
                if (xb_login_parse_port(hostport + close_br + 2, hp_len - close_br - 2, &out->port) != 0) {
                    return -1;
                }
            }
        } else {
            size_t colon = hp_len;
            for (size_t i = 0; i < hp_len; i++) {
                if (hostport[i] == ':') {
                    colon = i;
                    break;
                }
            }
            if (colon > 0) {
                if (xb_login_percent_decode(hostport, colon, out->host, sizeof(out->host)) != 0) {
                    return -1;
                }
            }
            if (colon < hp_len) {
                if (xb_login_parse_port(hostport + colon + 1, hp_len - colon - 1, &out->port) != 0) {
                    return -1;
                }
            }
        }
    }

    if (out->host[0] == '\0' && out->socket_path[0] == '\0') return -1;
    if (out->db[0] == '\0') return -1;
    return 0;
}

static void xb_login_dsn_clear(XbLoginDsn *d) {
    if (!d) return;
    OPENSSL_cleanse(d->pass, sizeof(d->pass));
    OPENSSL_cleanse(d->user, sizeof(d->user));
    OPENSSL_cleanse(d, sizeof(*d));
}

static XbMySql *xb_login_pool_take(const uint8_t dsn_hash[32], uint64_t *out_last_ms) {
    XbMySql *conn = NULL;
    xb_login_lock(&xb_login_pool_lock);
    for (size_t i = 0; i < XB_LOGIN_POOL_SLOTS; i++) {
        if (xb_login_pool[i].used && xb_login_pool[i].conn &&
            CRYPTO_memcmp(xb_login_pool[i].dsn_hash, dsn_hash, 32) == 0) {
            conn = xb_login_pool[i].conn;
            *out_last_ms = xb_login_pool[i].last_used_ms;
            xb_login_pool[i].conn = NULL;
            xb_login_pool[i].used = 0;
            xb_login_pool[i].last_used_ms = 0;
            memset(xb_login_pool[i].dsn_hash, 0, 32);
            break;
        }
    }
    xb_login_unlock(&xb_login_pool_lock);
    return conn;
}

static void xb_login_pool_put(const uint8_t dsn_hash[32], XbMySql *conn) {
    if (!conn) return;
    uint64_t now = xb_login_now_ms();
    int stored = 0;
    size_t victim = 0;
    uint64_t oldest = UINT64_MAX;
    XbMySql *evicted = NULL;

    xb_login_lock(&xb_login_pool_lock);
    for (size_t i = 0; i < XB_LOGIN_POOL_SLOTS; i++) {
        if (!xb_login_pool[i].used) {
            xb_login_pool[i].conn = conn;
            memcpy(xb_login_pool[i].dsn_hash, dsn_hash, 32);
            xb_login_pool[i].last_used_ms = now;
            xb_login_pool[i].used = 1;
            stored = 1;
            break;
        }
        if (xb_login_pool[i].last_used_ms < oldest) {
            oldest = xb_login_pool[i].last_used_ms;
            victim = i;
        }
    }
    if (!stored) {
        evicted = xb_login_pool[victim].conn;
        xb_login_pool[victim].conn = conn;
        memcpy(xb_login_pool[victim].dsn_hash, dsn_hash, 32);
        xb_login_pool[victim].last_used_ms = now;
        xb_login_pool[victim].used = 1;
    }
    xb_login_unlock(&xb_login_pool_lock);

    if (evicted) {
        xb_maria.close_conn(evicted);
    }
}

static XbMySql *xb_login_connect(const XbLoginDsn *dsn) {
    XbMySql *conn = xb_maria.init(NULL);
    if (!conn) return NULL;

    unsigned int connect_timeout = 3u;
    unsigned int read_timeout = 5u;
    unsigned int write_timeout = 5u;
    unsigned int local_infile = 0u;
    XbMyBool reconnect = 0;
    const char *charset = "utf8mb4";

    (void)xb_maria.options(conn, XB_MYSQL_OPT_CONNECT_TIMEOUT, &connect_timeout);
    (void)xb_maria.options(conn, XB_MYSQL_OPT_READ_TIMEOUT, &read_timeout);
    (void)xb_maria.options(conn, XB_MYSQL_OPT_WRITE_TIMEOUT, &write_timeout);
    (void)xb_maria.options(conn, XB_MYSQL_OPT_LOCAL_INFILE, &local_infile);
    (void)xb_maria.options(conn, XB_MYSQL_OPT_RECONNECT, &reconnect);
    (void)xb_maria.options(conn, XB_MYSQL_SET_CHARSET_NAME, charset);

    int use_socket = (dsn->socket_path[0] != '\0' &&
                      (dsn->host[0] == '\0' || strcasecmp(dsn->host, "localhost") == 0));
    unsigned int proto = use_socket ? XB_MYSQL_PROTOCOL_SOCKET : XB_MYSQL_PROTOCOL_TCP;
    (void)xb_maria.options(conn, XB_MYSQL_OPT_PROTOCOL, &proto);

    if (dsn->ssl_ca[0] != '\0') {
        (void)xb_maria.options(conn, XB_MYSQL_OPT_SSL_CA, dsn->ssl_ca);
    }
    if (dsn->ssl_mode == XB_LOGIN_SSL_DISABLED) {
        XbMyBool enforce = 0;
        XbMyBool verify = 0;
        (void)xb_maria.options(conn, XB_MYSQL_OPT_SSL_ENFORCE, &enforce);
        (void)xb_maria.options(conn, XB_MYSQL_OPT_SSL_VERIFY_SERVER_CERT, &verify);
    } else if (dsn->ssl_mode == XB_LOGIN_SSL_REQUIRED) {
        XbMyBool enforce = 1;
        XbMyBool verify = 0;
        (void)xb_maria.options(conn, XB_MYSQL_OPT_SSL_ENFORCE, &enforce);
        (void)xb_maria.options(conn, XB_MYSQL_OPT_SSL_VERIFY_SERVER_CERT, &verify);
    } else if (dsn->ssl_mode == XB_LOGIN_SSL_VERIFY_CA ||
               dsn->ssl_mode == XB_LOGIN_SSL_VERIFY_IDENTITY) {
        XbMyBool enforce = 1;
        XbMyBool verify = 1;
        (void)xb_maria.options(conn, XB_MYSQL_OPT_SSL_ENFORCE, &enforce);
        (void)xb_maria.options(conn, XB_MYSQL_OPT_SSL_VERIFY_SERVER_CERT, &verify);
    }

    const char *host = use_socket ? "localhost" : (dsn->host[0] ? dsn->host : NULL);
    const char *sock = use_socket ? dsn->socket_path : NULL;
    unsigned int port = use_socket ? 0u : dsn->port;
    const char *user = dsn->user[0] ? dsn->user : NULL;
    const char *pass = dsn->pass[0] ? dsn->pass : NULL;

    if (!xb_maria.real_connect(conn, host, user, pass, dsn->db, port, sock, 0UL)) {
        xb_maria.close_conn(conn);
        return NULL;
    }
    if (xb_maria.set_character_set(conn, charset) != 0) {
        xb_maria.close_conn(conn);
        return NULL;
    }
    return conn;
}

static size_t xb_login_trim_left(const char *s, size_t len) {
    size_t i = 0;
    while (i < len) {
        unsigned char c = (unsigned char)s[i];
        if (c != ' ' && c != '\t' && c != '\r' && c != '\n') break;
        i++;
    }
    return i;
}

static size_t xb_login_trim_right(const char *s, size_t len) {
    while (len > 0) {
        unsigned char c = (unsigned char)s[len - 1];
        if (c != ' ' && c != '\t' && c != '\r' && c != '\n') break;
        len--;
    }
    return len;
}

static int xb_login_starts_with_ci(const char *s, size_t len, const char *kw) {
    size_t klen = strlen(kw);
    if (len < klen) return 0;
    if (strncasecmp(s, kw, klen) != 0) return 0;
    if (len == klen) return 1;
    unsigned char next = (unsigned char)s[klen];
    return (next == ' ' || next == '\t' || next == '\r' || next == '\n' || next == ';');
}

static int xb_login_is_tx_begin(const char *s, size_t len) {
    return xb_login_starts_with_ci(s, len, "START TRANSACTION") ||
           xb_login_starts_with_ci(s, len, "BEGIN");
}

static int xb_login_is_tx_end(const char *s, size_t len) {
    return xb_login_starts_with_ci(s, len, "COMMIT") ||
           xb_login_starts_with_ci(s, len, "ROLLBACK");
}

static int xb_login_split_sql(const char *sql, size_t len,
                              XbSqlSlice *out, size_t max_stmts, size_t *out_count) {
    size_t count = 0;
    size_t start = 0;
    int in_sq = 0;
    int in_bt = 0;

    for (size_t i = 0; i < len; i++) {
        char c = sql[i];
        if (c == '\0') return -1;
        if (in_sq) {
            if (c == '\\' && i + 1 < len) {
                i++;
                continue;
            }
            if (c == '\'') {
                if (i + 1 < len && sql[i + 1] == '\'') {
                    i++;
                } else {
                    in_sq = 0;
                }
            }
        } else if (in_bt) {
            if (c == '`') {
                if (i + 1 < len && sql[i + 1] == '`') {
                    i++;
                } else {
                    in_bt = 0;
                }
            }
        } else {
            if (c == '\'') {
                in_sq = 1;
            } else if (c == '`') {
                in_bt = 1;
            } else if (c == ';') {
                size_t l = xb_login_trim_left(sql + start, i - start);
                size_t r = xb_login_trim_right(sql + start + l, (i - start) - l);
                if (r > 0) {
                    if (count >= max_stmts) return -1;
                    out[count].ptr = sql + start + l;
                    out[count].len = r;
                    count++;
                }
                start = i + 1;
            }
        }
    }
    if (in_sq || in_bt) return -1;
    if (start < len) {
        size_t l = xb_login_trim_left(sql + start, len - start);
        size_t r = xb_login_trim_right(sql + start + l, (len - start) - l);
        if (r > 0) {
            if (count >= max_stmts) return -1;
            out[count].ptr = sql + start + l;
            out[count].len = r;
            count++;
        }
    }
    if (count == 0) return -1;
    *out_count = count;
    return 0;
}

static void xb_login_put_u32_le(uint8_t *dst, uint32_t v) {
    dst[0] = (uint8_t)(v & 0xffu);
    dst[1] = (uint8_t)((v >> 8) & 0xffu);
    dst[2] = (uint8_t)((v >> 16) & 0xffu);
    dst[3] = (uint8_t)((v >> 24) & 0xffu);
}

static void xb_login_put_u64_le(uint8_t *dst, uint64_t v) {
    dst[0] = (uint8_t)(v & 0xffu);
    dst[1] = (uint8_t)((v >> 8) & 0xffu);
    dst[2] = (uint8_t)((v >> 16) & 0xffu);
    dst[3] = (uint8_t)((v >> 24) & 0xffu);
    dst[4] = (uint8_t)((v >> 32) & 0xffu);
    dst[5] = (uint8_t)((v >> 40) & 0xffu);
    dst[6] = (uint8_t)((v >> 48) & 0xffu);
    dst[7] = (uint8_t)((v >> 56) & 0xffu);
}

static int64_t xb_login_serialize_result(XbMySqlRes *res, uint64_t affected,
                                         uint8_t *out, size_t cap) {
    if (!out || cap < 16u) return -5;
    size_t pos = 16u;
    uint32_t rows = 0;
    uint32_t cols = 0;

    if (res) {
        unsigned int ncols = xb_maria.num_fields(res);
        if (ncols > XB_LOGIN_MAX_COLS) return -6;
        cols = (uint32_t)ncols;

        XbMySqlRow row;
        while ((row = xb_maria.fetch_row(res)) != NULL) {
            if (rows >= XB_LOGIN_MAX_ROWS) return -6;
            unsigned long *lengths = xb_maria.fetch_lengths(res);
            if (!lengths && ncols > 0) return -7;
            for (unsigned int c = 0; c < ncols; c++) {
                if (cap - pos < 4u) return -5;
                if (!row[c]) {
                    xb_login_put_u32_le(out + pos, 0xffffffffu);
                    pos += 4u;
                } else {
                    unsigned long clen = lengths[c];
                    if (clen > XB_LOGIN_MAX_CELL || clen == 0xffffffffu) return -6;
                    if (cap - pos - 4u < (size_t)clen) return -5;
                    xb_login_put_u32_le(out + pos, (uint32_t)clen);
                    pos += 4u;
                    if (clen > 0) {
                        memcpy(out + pos, row[c], (size_t)clen);
                        pos += (size_t)clen;
                    }
                }
            }
            rows++;
        }
    }

    xb_login_put_u32_le(out, rows);
    xb_login_put_u32_le(out + 4, cols);
    xb_login_put_u64_le(out + 8, affected);
    return (int64_t)pos;
}

static int xb_login_is_conn_error(unsigned int err) {
    return err == XB_MYSQL_CR_SERVER_GONE_ERROR ||
           err == XB_MYSQL_CR_SERVER_LOST ||
           err == XB_MYSQL_CR_SERVER_LOST_EXTENDED;
}

int64_t xb_login_sql(const uint8_t *dsn, size_t dsn_len,
                     const uint8_t *sql, size_t sql_len,
                     uint8_t *out, size_t cap) {
    if (!dsn || !sql || !out || cap < 16u || cap > XB_LOGIN_MAX_OUT) return -1;
    if (dsn_len == 0 || dsn_len > XB_LOGIN_MAX_DSN) return -1;
    if (sql_len == 0 || sql_len > XB_LOGIN_MAX_SQL) return -1;

    XbSqlSlice stmts[XB_LOGIN_MAX_STMTS];
    size_t stmt_count = 0;
    if (xb_login_split_sql((const char *)sql, sql_len, stmts, XB_LOGIN_MAX_STMTS, &stmt_count) != 0) {
        return -1;
    }

    XbLoginDsn parsed;
    if (xb_login_parse_dsn((const char *)dsn, dsn_len, &parsed) != 0) {
        xb_login_dsn_clear(&parsed);
        return -1;
    }

    if (!xb_maria_load()) {
        xb_login_dsn_clear(&parsed);
        return -2;
    }

    uint8_t dsn_hash[32];
    unsigned int dsn_hlen = 0;
    if (EVP_Digest(dsn, dsn_len, dsn_hash, &dsn_hlen, EVP_sha256(), NULL) != 1 || dsn_hlen != 32u) {
        xb_login_dsn_clear(&parsed);
        return -7;
    }

    uint64_t last_ms = 0;
    XbMySql *conn = xb_login_pool_take(dsn_hash, &last_ms);
    if (conn) {
        uint64_t now = xb_login_now_ms();
        if (now >= last_ms && (now - last_ms) >= XB_LOGIN_PING_IDLE_MS) {
            if (xb_maria.ping(conn) != 0) {
                xb_maria.close_conn(conn);
                conn = NULL;
            }
        }
    }
    if (!conn) {
        conn = xb_login_connect(&parsed);
    }
    xb_login_dsn_clear(&parsed);
    if (!conn) return -3;

    int in_tx = 0;
    int broken = 0;
    int64_t ret = -7;
    uint64_t affected = 0;
    XbMySqlRes *last_res = NULL;

    if (xb_maria.autocommit(conn, 1) != 0) {
        broken = 1;
        ret = -3;
        goto cleanup;
    }

    for (size_t i = 0; i < stmt_count; i++) {
        const char *st = stmts[i].ptr;
        size_t slen = stmts[i].len;
        int starts_tx = xb_login_is_tx_begin(st, slen);
        int ends_tx = xb_login_is_tx_end(st, slen);

        if (xb_maria.real_query(conn, st, (unsigned long)slen) != 0) {
            unsigned int err = xb_maria.err_no(conn);
            if (xb_login_is_conn_error(err)) broken = 1;
            if (in_tx && !broken) {
                if (xb_maria.rollback(conn) != 0) broken = 1;
                in_tx = 0;
            }
            ret = -4;
            goto cleanup;
        }

        if (starts_tx) {
            in_tx = 1;
        } else if (ends_tx) {
            in_tx = 0;
        }

        unsigned int nfields = xb_maria.field_count(conn);
        if (nfields > 0) {
            XbMySqlRes *res = xb_maria.store_result(conn);
            if (!res) {
                unsigned int err = xb_maria.err_no(conn);
                if (xb_login_is_conn_error(err)) broken = 1;
                if (in_tx && !broken) {
                    if (xb_maria.rollback(conn) != 0) broken = 1;
                    in_tx = 0;
                }
                ret = -4;
                goto cleanup;
            }
            if (last_res) xb_maria.free_result(last_res);
            last_res = res;
        } else if (!starts_tx && !ends_tx) {
            XbMyU64 aff = xb_maria.affected_rows(conn);
            if (aff != (XbMyU64)(~0ULL)) {
                affected = (uint64_t)aff;
            }
        }
    }

    if (in_tx) {
        if (xb_maria.rollback(conn) != 0) broken = 1;
        in_tx = 0;
        ret = -7;
        goto cleanup;
    }

    ret = xb_login_serialize_result(last_res, affected, out, cap);

cleanup:
    if (last_res) xb_maria.free_result(last_res);
    if (in_tx && !broken) {
        if (xb_maria.rollback(conn) != 0) broken = 1;
    }
    if (broken) {
        xb_maria.close_conn(conn);
    } else {
        xb_login_pool_put(dsn_hash, conn);
    }
    return ret;
}
