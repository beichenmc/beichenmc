/*
 * xb_login_password.inc — Password hashing/verification and RFC 6238 TOTP shim
 * for xbeichen-proxy login auth.
 *
 * Included at the bottom of pkg/xb_ossl/c_shim/xb_ossl.c so existing OpenSSL
 * helpers (xb_digest, xb_hmac_sha1, xb_empty_bytes) are in scope.
 *
 * Uses established system libraries only:
 *   - OpenSSL 3.0+ (already linked via xb_ossl): RAND_bytes, EVP digests,
 *     EVP HMAC-SHA1, PKCS5_PBKDF2_HMAC, EVP_EncodeBlock, CRYPTO_memcmp,
 *     OPENSSL_cleanse.
 *   - libcrypt.so.1 via dlopen/dlsym: crypt_r and crypt_gensalt_rn (bcrypt).
 *   - libargon2.so.1 via dlopen/dlsym: argon2id_hash_encoded,
 *     argon2{id,i,d}_verify, argon2_encodedlen (Argon2 PHC strings).
 *
 * Security invariants:
 *   - Constant-time digest/hash comparison (CRYPTO_memcmp; ASCII hex normalized
 *     branchlessly before comparison; TOTP evaluates all skew steps).
 *   - Strict input bounds and cost bounds before invoking slow KDFs.
 *   - Zero stdout/stderr/log output of credentials, hashes, salts, or secrets.
 *   - All sensitive stack and heap buffers are cleansed with OPENSSL_cleanse.
 */

#ifndef _WIN32
#include <crypt.h>
#include <dlfcn.h>
#include <pthread.h>
#endif

enum {
    XB_LP_OP_VERIFY = 1u,
    XB_LP_OP_HASH = 2u,
    XB_LP_OP_RANDOM_HASH = 3u,
    XB_LP_OP_TOTP_CHECK = 4u
};

enum {
    XB_LP_SCHEME_UNKNOWN = 0,
    XB_LP_SCHEME_AUTHME_SHA256 = 1,
    XB_LP_SCHEME_BCRYPT = 2,
    XB_LP_SCHEME_ARGON2ID = 3,
    XB_LP_SCHEME_PBKDF2_SHA256 = 4
};

#define XB_LP_MAX_PASSWORD 511u
#define XB_LP_MAX_STORED 512u
#define XB_LP_MAX_SCHEME 64u
#define XB_LP_MAX_SALT 128u
#define XB_LP_MAX_PBKDF2_DK 128u
#define XB_LP_MAX_PBKDF2_ROUNDS 1000000u
#define XB_LP_PBKDF2_DEFAULT_ROUNDS 10000u
#define XB_LP_BCRYPT_LEN 60u
#define XB_LP_BCRYPT_MIN_COST 4u
#define XB_LP_BCRYPT_MAX_COST 15u
#define XB_LP_BCRYPT_DEFAULT_COST 10ul
#define XB_LP_ARGON2_MIN_M 8u
#define XB_LP_ARGON2_MAX_M 262144u
#define XB_LP_ARGON2_MIN_T 1u
#define XB_LP_ARGON2_MAX_T 16u
#define XB_LP_ARGON2_MIN_P 1u
#define XB_LP_ARGON2_MAX_P 16u
#define XB_LP_ARGON2_DEFAULT_T 2u
#define XB_LP_ARGON2_DEFAULT_M 19456u
#define XB_LP_ARGON2_DEFAULT_P 1u
#define XB_LP_ARGON2_TYPE_ID 2
#define XB_LP_ARGON2_OK 0
#define XB_LP_MAX_TOTP_SECRET_B32 256u
#define XB_LP_MAX_TOTP_SECRET_RAW 128u
#define XB_LP_MAX_TOTP_CODE 32u

/* ------------------------------------------------------------------------- */
/* Lazy dlopen bindings for libcrypt.so.1 and libargon2.so.1                 */
/* ------------------------------------------------------------------------- */

#ifndef _WIN32
typedef char *(*xb_fn_crypt_r)(const char *phrase, const char *setting,
                               struct crypt_data *data);
typedef char *(*xb_fn_crypt_gensalt_rn)(const char *prefix, unsigned long count,
                                        const char *rbytes, int nrbytes,
                                        char *output, int output_size);
#endif

typedef int (*xb_fn_argon2id_hash_encoded)(uint32_t t_cost, uint32_t m_cost,
                                           uint32_t parallelism,
                                           const void *pwd, size_t pwdlen,
                                           const void *salt, size_t saltlen,
                                           size_t hashlen,
                                           char *encoded, size_t encodedlen);
typedef int (*xb_fn_argon2_verify)(const char *encoded,
                                   const void *pwd, size_t pwdlen);
typedef size_t (*xb_fn_argon2_encodedlen)(uint32_t t_cost, uint32_t m_cost,
                                          uint32_t parallelism,
                                          uint32_t saltlen, uint32_t hashlen,
                                          int type);

#ifndef _WIN32
typedef struct XbCryptApi {
    void *handle;
    xb_fn_crypt_r crypt_r;
    xb_fn_crypt_gensalt_rn crypt_gensalt_rn;
    int ready;
} XbCryptApi;
#endif

typedef struct XbArgon2Api {
    void *handle;
    xb_fn_argon2id_hash_encoded hash_encoded;
    xb_fn_argon2_verify verify_id;
    xb_fn_argon2_verify verify_i;
    xb_fn_argon2_verify verify_d;
    xb_fn_argon2_encodedlen encodedlen;
    int ready;
} XbArgon2Api;

static void *xb_lp_dl_open_safe(const wchar_t *win_name, const char *posix_name) {
#ifdef _WIN32
    (void)posix_name;
    return (void *)LoadLibraryExW(
        win_name, NULL,
        LOAD_LIBRARY_SEARCH_APPLICATION_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32);
#else
    (void)win_name;
    return dlopen(posix_name, RTLD_LAZY | RTLD_LOCAL);
#endif
}

static void *xb_lp_dl_sym(void *h, const char *sym) {
#ifdef _WIN32
    return (void *)GetProcAddress((HMODULE)h, sym);
#else
    return dlsym(h, sym);
#endif
}

static void xb_lp_dl_close(void *h) {
#ifdef _WIN32
    (void)FreeLibrary((HMODULE)h);
#else
    (void)dlclose(h);
#endif
}

#ifndef _WIN32
static pthread_once_t g_xb_crypt_once = PTHREAD_ONCE_INIT;
static XbCryptApi g_xb_crypt;

static void xb_lp_init_crypt(void) {
    void *h = xb_lp_dl_open_safe(NULL, "libcrypt.so.1");
    if (!h) {
        return;
    }
    xb_fn_crypt_r fn_crypt = NULL;
    xb_fn_crypt_gensalt_rn fn_gensalt = NULL;
    *(void **)(&fn_crypt) = xb_lp_dl_sym(h, "crypt_r");
    *(void **)(&fn_gensalt) = xb_lp_dl_sym(h, "crypt_gensalt_rn");
    if (!fn_crypt || !fn_gensalt) {
        xb_lp_dl_close(h);
        return;
    }
    g_xb_crypt.handle = h;
    g_xb_crypt.crypt_r = fn_crypt;
    g_xb_crypt.crypt_gensalt_rn = fn_gensalt;
    g_xb_crypt.ready = 1;
}

static const XbCryptApi *xb_lp_crypt_api(void) {
    pthread_once(&g_xb_crypt_once, xb_lp_init_crypt);
    return g_xb_crypt.ready ? &g_xb_crypt : NULL;
}
#endif

static XbArgon2Api g_xb_argon2;

static void xb_lp_init_argon2(void) {
    void *h = xb_lp_dl_open_safe(L"libargon2.dll", "libargon2.so.1");
    if (!h) {
        return;
    }
    xb_fn_argon2id_hash_encoded fn_hash =
        (xb_fn_argon2id_hash_encoded)xb_lp_dl_sym(h, "argon2id_hash_encoded");
    xb_fn_argon2_verify fn_vid =
        (xb_fn_argon2_verify)xb_lp_dl_sym(h, "argon2id_verify");
    xb_fn_argon2_verify fn_vi =
        (xb_fn_argon2_verify)xb_lp_dl_sym(h, "argon2i_verify");
    xb_fn_argon2_verify fn_vd =
        (xb_fn_argon2_verify)xb_lp_dl_sym(h, "argon2d_verify");
    xb_fn_argon2_encodedlen fn_elen =
        (xb_fn_argon2_encodedlen)xb_lp_dl_sym(h, "argon2_encodedlen");
    if (!fn_hash || !fn_vid || !fn_vi || !fn_vd || !fn_elen) {
        xb_lp_dl_close(h);
        return;
    }
    g_xb_argon2.handle = h;
    g_xb_argon2.hash_encoded = fn_hash;
    g_xb_argon2.verify_id = fn_vid;
    g_xb_argon2.verify_i = fn_vi;
    g_xb_argon2.verify_d = fn_vd;
    g_xb_argon2.encodedlen = fn_elen;
    g_xb_argon2.ready = 1;
}

#ifdef _WIN32
static INIT_ONCE g_xb_argon2_once = INIT_ONCE_STATIC_INIT;

static BOOL CALLBACK xb_lp_init_argon2_cb(PINIT_ONCE once, PVOID param, PVOID *ctx) {
    (void)once;
    (void)param;
    (void)ctx;
    xb_lp_init_argon2();
    return TRUE;
}
#else
static pthread_once_t g_xb_argon2_once = PTHREAD_ONCE_INIT;
#endif

static const XbArgon2Api *xb_lp_argon2_api(void) {
#ifdef _WIN32
    (void)InitOnceExecuteOnce(&g_xb_argon2_once, xb_lp_init_argon2_cb, NULL, NULL);
#else
    pthread_once(&g_xb_argon2_once, xb_lp_init_argon2);
#endif
    return g_xb_argon2.ready ? &g_xb_argon2 : NULL;
}

/* ------------------------------------------------------------------------- */
/* Small constant-time, encoding, and parsing helpers                        */
/* ------------------------------------------------------------------------- */

static int xb_lp_is_space(uint8_t c) {
    return c == ' ' || c == '\t' || c == '\r' || c == '\n' || c == '\v' || c == '\f';
}

static uint8_t xb_lp_ascii_lower(uint8_t c) {
    uint8_t is_upper = (uint8_t)((c >= 'A') & (c <= 'Z'));
    return (uint8_t)(c + (uint8_t)(is_upper * 32u));
}

static int xb_lp_is_hex(uint8_t c) {
    return (c >= '0' && c <= '9') || (c >= 'a' && c <= 'f') || (c >= 'A' && c <= 'F');
}

static int xb_lp_has_nul(const uint8_t *p, size_t len) {
    return (len > 0 && p && memchr(p, '\0', len) != NULL);
}

static int xb_lp_starts_with(const uint8_t *p, size_t len, const char *prefix) {
    size_t plen = strlen(prefix);
    return len >= plen && memcmp(p, prefix, plen) == 0;
}

static void xb_lp_trim(const uint8_t **ptr, size_t *len) {
    const uint8_t *p = *ptr;
    size_t n = *len;
    while (n > 0 && xb_lp_is_space(p[0])) {
        p++;
        n--;
    }
    while (n > 0 && xb_lp_is_space(p[n - 1u])) {
        n--;
    }
    *ptr = p;
    *len = n;
}

static void xb_lp_hex_lower(const uint8_t *src, size_t len, uint8_t *out) {
    static const uint8_t lut[16] = "0123456789abcdef";
    for (size_t i = 0; i < len; i++) {
        out[i * 2u] = lut[(src[i] >> 4) & 0x0fu];
        out[i * 2u + 1u] = lut[src[i] & 0x0fu];
    }
}

static int xb_lp_ct_eq_hex_ci(const uint8_t *digest, size_t dlen,
                              const uint8_t *expected, size_t elen) {
    if (dlen == 0 || dlen > 64u || elen != dlen * 2u) {
        return 0;
    }
    uint8_t calc[128];
    uint8_t norm[128];
    int non_hex = 0;
    xb_lp_hex_lower(digest, dlen, calc);
    for (size_t i = 0; i < elen; i++) {
        non_hex |= (!xb_lp_is_hex(expected[i]));
        norm[i] = xb_lp_ascii_lower(expected[i]);
    }
    int eq = (CRYPTO_memcmp(calc, norm, elen) == 0);
    OPENSSL_cleanse(calc, sizeof(calc));
    OPENSSL_cleanse(norm, sizeof(norm));
    return (non_hex == 0 && eq) ? 1 : 0;
}

static int xb_lp_parse_u32_strict(const uint8_t *p, size_t len, uint32_t *out) {
    if (!p || len == 0 || len > 10u || !out) {
        return 0;
    }
    uint64_t val = 0;
    for (size_t i = 0; i < len; i++) {
        uint8_t c = p[i];
        if (c < '0' || c > '9') {
            return 0;
        }
        val = val * 10u + (uint64_t)(c - '0');
        if (val > 0xffffffffu) {
            return 0;
        }
    }
    *out = (uint32_t)val;
    return 1;
}

static int xb_lp_b64_val(uint8_t c) {
    if (c >= 'A' && c <= 'Z') return (int)(c - 'A');
    if (c >= 'a' && c <= 'z') return (int)(c - 'a') + 26;
    if (c >= '0' && c <= '9') return (int)(c - '0') + 52;
    if (c == '+') return 62;
    if (c == '/') return 63;
    return -1;
}

/* Strict RFC 4648 standard Base64 decode; accepts padded or unpadded input. */
static int xb_lp_b64_decode_strict(const uint8_t *in, size_t in_len,
                                   uint8_t *out, size_t out_cap,
                                   size_t *out_len) {
    if (!in || !out || !out_len || in_len == 0) {
        return 0;
    }
    size_t eff_len = in_len;
    size_t pad = 0;
    while (eff_len > 0 && in[eff_len - 1u] == '=') {
        eff_len--;
        pad++;
    }
    if (pad > 2u || eff_len == 0) {
        return 0;
    }
    if (pad > 0 && (in_len % 4u) != 0u) {
        return 0;
    }
    size_t rem = eff_len % 4u;
    if (rem == 1u) {
        return 0;
    }
    size_t full_groups = eff_len / 4u;
    size_t expected_out = full_groups * 3u + (rem == 2u ? 1u : (rem == 3u ? 2u : 0u));
    if (expected_out > out_cap) {
        return 0;
    }
    size_t pos = 0;
    for (size_t i = 0; i < full_groups; i++) {
        int a = xb_lp_b64_val(in[i * 4u]);
        int b = xb_lp_b64_val(in[i * 4u + 1u]);
        int c = xb_lp_b64_val(in[i * 4u + 2u]);
        int d = xb_lp_b64_val(in[i * 4u + 3u]);
        if (a < 0 || b < 0 || c < 0 || d < 0) {
            OPENSSL_cleanse(out, pos);
            return 0;
        }
        uint32_t triple = ((uint32_t)a << 18) | ((uint32_t)b << 12) |
                          ((uint32_t)c << 6) | (uint32_t)d;
        out[pos++] = (uint8_t)((triple >> 16) & 0xffu);
        out[pos++] = (uint8_t)((triple >> 8) & 0xffu);
        out[pos++] = (uint8_t)(triple & 0xffu);
    }
    if (rem == 2u) {
        int a = xb_lp_b64_val(in[full_groups * 4u]);
        int b = xb_lp_b64_val(in[full_groups * 4u + 1u]);
        if (a < 0 || b < 0) {
            OPENSSL_cleanse(out, pos);
            return 0;
        }
        uint32_t val = ((uint32_t)a << 6) | (uint32_t)b;
        out[pos++] = (uint8_t)((val >> 4) & 0xffu);
    } else if (rem == 3u) {
        int a = xb_lp_b64_val(in[full_groups * 4u]);
        int b = xb_lp_b64_val(in[full_groups * 4u + 1u]);
        int c = xb_lp_b64_val(in[full_groups * 4u + 2u]);
        if (a < 0 || b < 0 || c < 0) {
            OPENSSL_cleanse(out, pos);
            return 0;
        }
        uint32_t val = ((uint32_t)a << 12) | ((uint32_t)b << 6) | (uint32_t)c;
        out[pos++] = (uint8_t)((val >> 10) & 0xffu);
        out[pos++] = (uint8_t)((val >> 2) & 0xffu);
    }
    *out_len = pos;
    return 1;
}

static int xb_lp_resolve_scheme(const uint8_t *param, size_t param_len) {
    if (param_len > XB_LP_MAX_SCHEME) {
        return XB_LP_SCHEME_UNKNOWN;
    }
    const uint8_t *p = param ? param : xb_empty_bytes;
    size_t n = param_len;
    xb_lp_trim(&p, &n);
    if (n == 0) {
        return XB_LP_SCHEME_AUTHME_SHA256;
    }
    char norm[XB_LP_MAX_SCHEME + 1u];
    for (size_t i = 0; i < n; i++) {
        norm[i] = (char)xb_lp_ascii_lower(p[i]);
    }
    norm[n] = '\0';
    if (strcmp(norm, "auto") == 0 ||
        strcmp(norm, "authme_fastlogin") == 0 ||
        strcmp(norm, "authme-fastlogin") == 0 ||
        strcmp(norm, "authme") == 0 ||
        strcmp(norm, "authme_sha256") == 0 ||
        strcmp(norm, "authme-sha256") == 0 ||
        strcmp(norm, "sha256") == 0) {
        return XB_LP_SCHEME_AUTHME_SHA256;
    }
    if (strcmp(norm, "bcrypt") == 0 ||
        strcmp(norm, "2a") == 0 ||
        strcmp(norm, "limboauth") == 0 ||
        strcmp(norm, "veloauth") == 0 ||
        strcmp(norm, "nlogin") == 0) {
        return XB_LP_SCHEME_BCRYPT;
    }
    if (strcmp(norm, "argon2id") == 0 ||
        strcmp(norm, "argon2") == 0 ||
        strcmp(norm, "fastlogin") == 0) {
        return XB_LP_SCHEME_ARGON2ID;
    }
    if (strcmp(norm, "pbkdf2_sha256") == 0 ||
        strcmp(norm, "pbkdf2-sha256") == 0 ||
        strcmp(norm, "pbkdf2") == 0) {
        return XB_LP_SCHEME_PBKDF2_SHA256;
    }
    return XB_LP_SCHEME_UNKNOWN;
}

/* ------------------------------------------------------------------------- */
/* Bcrypt (libcrypt.so.1 via dlopen)                                         */
/* ------------------------------------------------------------------------- */

static int xb_lp_is_bcrypt_radix64(uint8_t c) {
    return (c >= '0' && c <= '9') || (c >= 'A' && c <= 'Z') ||
           (c >= 'a' && c <= 'z') || c == '.' || c == '/';
}

static int xb_lp_valid_bcrypt_hash(const uint8_t *s, size_t len) {
    if (len != XB_LP_BCRYPT_LEN) {
        return 0;
    }
    if (s[0] != '$' || s[1] != '2' || s[3] != '$' || s[6] != '$') {
        return 0;
    }
    if (s[2] != 'a' && s[2] != 'b' && s[2] != 'y' && s[2] != 'x') {
        return 0;
    }
    if (s[4] < '0' || s[4] > '9' || s[5] < '0' || s[5] > '9') {
        return 0;
    }
    unsigned cost = (unsigned)(s[4] - '0') * 10u + (unsigned)(s[5] - '0');
    if (cost < XB_LP_BCRYPT_MIN_COST || cost > XB_LP_BCRYPT_MAX_COST) {
        return 0;
    }
    for (size_t i = 7u; i < len; i++) {
        if (!xb_lp_is_bcrypt_radix64(s[i])) {
            return 0;
        }
    }
    return 1;
}

static int xb_lp_verify_bcrypt(const uint8_t *pw, size_t pw_len,
                               const uint8_t *stored, size_t stored_len) {
    if (pw_len > XB_LP_MAX_PASSWORD || xb_lp_has_nul(pw, pw_len)) {
        return 0;
    }
    if (!xb_lp_valid_bcrypt_hash(stored, stored_len)) {
        return 0;
    }
#ifdef _WIN32
    /* libcrypt.so.1 is unavailable on Windows; fail closed. */
    return 0;
#else
    const XbCryptApi *api = xb_lp_crypt_api();
    if (!api) {
        return 0;
    }
    struct crypt_data *cd = (struct crypt_data *)calloc(1u, sizeof(*cd));
    if (!cd) {
        return 0;
    }
    char pw_buf[XB_LP_MAX_PASSWORD + 1u];
    char st_buf[XB_LP_BCRYPT_LEN + 1u];
    if (pw_len > 0) {
        memcpy(pw_buf, pw, pw_len);
    }
    pw_buf[pw_len] = '\0';
    memcpy(st_buf, stored, XB_LP_BCRYPT_LEN);
    st_buf[XB_LP_BCRYPT_LEN] = '\0';

    int ok = 0;
    char *res = api->crypt_r(pw_buf, st_buf, cd);
    if (res && res[0] != '*') {
        size_t rlen = strnlen(res, CRYPT_OUTPUT_SIZE);
        if (rlen == XB_LP_BCRYPT_LEN &&
            CRYPTO_memcmp(res, st_buf, XB_LP_BCRYPT_LEN) == 0) {
            ok = 1;
        }
    }

    OPENSSL_cleanse(pw_buf, sizeof(pw_buf));
    OPENSSL_cleanse(st_buf, sizeof(st_buf));
    OPENSSL_cleanse(cd, sizeof(*cd));
    free(cd);
    return ok;
#endif
}

static int64_t xb_lp_hash_bcrypt(const uint8_t *pw, size_t pw_len,
                                 uint8_t *out, size_t out_cap) {
    if (pw_len > XB_LP_MAX_PASSWORD || xb_lp_has_nul(pw, pw_len)) {
        return -1;
    }
    if (!out || out_cap < XB_LP_BCRYPT_LEN) {
        return -1;
    }
#ifdef _WIN32
    /* libcrypt.so.1 is unavailable on Windows; fail closed. */
    return -1;
#else
    const XbCryptApi *api = xb_lp_crypt_api();
    if (!api) {
        return -1;
    }
    uint8_t rbytes[16];
    if (RAND_bytes(rbytes, (int)sizeof(rbytes)) != 1) {
        return -1;
    }
    char setting[CRYPT_GENSALT_OUTPUT_SIZE];
    memset(setting, 0, sizeof(setting));
    char *sp = api->crypt_gensalt_rn("$2a$", XB_LP_BCRYPT_DEFAULT_COST,
                                     (const char *)rbytes, (int)sizeof(rbytes),
                                     setting, (int)sizeof(setting));
    OPENSSL_cleanse(rbytes, sizeof(rbytes));
    if (!sp || strncmp(sp, "$2a$10$", 7u) != 0) {
        OPENSSL_cleanse(setting, sizeof(setting));
        return -1;
    }
    struct crypt_data *cd = (struct crypt_data *)calloc(1u, sizeof(*cd));
    if (!cd) {
        OPENSSL_cleanse(setting, sizeof(setting));
        return -1;
    }
    char pw_buf[XB_LP_MAX_PASSWORD + 1u];
    if (pw_len > 0) {
        memcpy(pw_buf, pw, pw_len);
    }
    pw_buf[pw_len] = '\0';

    int64_t ret = -1;
    char *res = api->crypt_r(pw_buf, sp, cd);
    if (res && res[0] != '*') {
        size_t rlen = strnlen(res, CRYPT_OUTPUT_SIZE);
        if (rlen == XB_LP_BCRYPT_LEN && strncmp(res, "$2a$", 4u) == 0 && rlen <= out_cap) {
            memcpy(out, res, rlen);
            ret = (int64_t)rlen;
        }
    }

    OPENSSL_cleanse(pw_buf, sizeof(pw_buf));
    OPENSSL_cleanse(setting, sizeof(setting));
    OPENSSL_cleanse(cd, sizeof(*cd));
    free(cd);
    return ret;
#endif
}

/* ------------------------------------------------------------------------- */
/* Argon2 (libargon2.so.1 via dlopen, bounded cost checked before call)      */
/* ------------------------------------------------------------------------- */

static int xb_lp_is_argon2_b64(uint8_t c) {
    return (c >= 'A' && c <= 'Z') || (c >= 'a' && c <= 'z') ||
           (c >= '0' && c <= '9') || c == '+' || c == '/' || c == '=';
}

static int xb_lp_parse_argon2_header(const uint8_t *s, size_t len, int *out_kind) {
    if (!s || len == 0 || len > XB_LP_MAX_STORED || xb_lp_has_nul(s, len)) {
        return 0;
    }
    size_t pos = 0;
    int kind = -1;
    if (xb_lp_starts_with(s, len, "$argon2id$")) {
        kind = 2;
        pos = 10u;
    } else if (xb_lp_starts_with(s, len, "$argon2i$")) {
        kind = 1;
        pos = 9u;
    } else if (xb_lp_starts_with(s, len, "$argon2d$")) {
        kind = 0;
        pos = 9u;
    } else {
        return 0;
    }

    /* Optional version segment: v=19$ or v=16$ */
    if (pos + 2u < len && s[pos] == 'v' && s[pos + 1u] == '=') {
        size_t vstart = pos + 2u;
        const uint8_t *dollar = (const uint8_t *)memchr(s + vstart, '$', len - vstart);
        if (!dollar) {
            return 0;
        }
        size_t vlen = (size_t)(dollar - (s + vstart));
        uint32_t ver = 0;
        if (!xb_lp_parse_u32_strict(s + vstart, vlen, &ver)) {
            return 0;
        }
        if (ver != 19u && ver != 16u) {
            return 0;
        }
        pos = vstart + vlen + 1u;
    }

    /* Parameter segment: m=<M>,t=<T>,p=<P>$ */
    if (pos >= len) {
        return 0;
    }
    const uint8_t *pdollar = (const uint8_t *)memchr(s + pos, '$', len - pos);
    if (!pdollar) {
        return 0;
    }
    const uint8_t *params = s + pos;
    size_t plen = (size_t)(pdollar - params);
    if (!xb_lp_starts_with(params, plen, "m=")) {
        return 0;
    }
    const uint8_t *c1 = (const uint8_t *)memchr(params + 2u, ',', plen - 2u);
    if (!c1) {
        return 0;
    }
    uint32_t m_cost = 0;
    if (!xb_lp_parse_u32_strict(params + 2u, (size_t)(c1 - (params + 2u)), &m_cost)) {
        return 0;
    }
    size_t after_c1 = (size_t)((c1 + 1u) - params);
    if (after_c1 >= plen || !xb_lp_starts_with(params + after_c1, plen - after_c1, "t=")) {
        return 0;
    }
    size_t tstart = after_c1 + 2u;
    const uint8_t *c2 = (const uint8_t *)memchr(params + tstart, ',', plen - tstart);
    if (!c2) {
        return 0;
    }
    uint32_t t_cost = 0;
    if (!xb_lp_parse_u32_strict(params + tstart, (size_t)(c2 - (params + tstart)), &t_cost)) {
        return 0;
    }
    size_t after_c2 = (size_t)((c2 + 1u) - params);
    if (after_c2 >= plen || !xb_lp_starts_with(params + after_c2, plen - after_c2, "p=")) {
        return 0;
    }
    size_t pstart = after_c2 + 2u;
    uint32_t p_cost = 0;
    if (!xb_lp_parse_u32_strict(params + pstart, plen - pstart, &p_cost)) {
        return 0;
    }

    if (m_cost < XB_LP_ARGON2_MIN_M || m_cost > XB_LP_ARGON2_MAX_M) {
        return 0;
    }
    if (t_cost < XB_LP_ARGON2_MIN_T || t_cost > XB_LP_ARGON2_MAX_T) {
        return 0;
    }
    if (p_cost < XB_LP_ARGON2_MIN_P || p_cost > XB_LP_ARGON2_MAX_P) {
        return 0;
    }
    if (m_cost < 8u * p_cost) {
        return 0;
    }

    /* Salt and hash segments: <salt_b64>$<hash_b64> */
    pos = (size_t)((pdollar + 1u) - s);
    if (pos >= len) {
        return 0;
    }
    const uint8_t *sdollar = (const uint8_t *)memchr(s + pos, '$', len - pos);
    if (!sdollar) {
        return 0;
    }
    size_t salt_len = (size_t)(sdollar - (s + pos));
    size_t hash_start = pos + salt_len + 1u;
    if (hash_start >= len) {
        return 0;
    }
    size_t hash_len = len - hash_start;
    if (salt_len < 11u || salt_len > 128u || hash_len < 6u || hash_len > 128u) {
        return 0;
    }
    if (memchr(s + hash_start, '$', hash_len) != NULL) {
        return 0;
    }
    for (size_t i = 0; i < salt_len; i++) {
        if (!xb_lp_is_argon2_b64(s[pos + i])) {
            return 0;
        }
    }
    for (size_t i = 0; i < hash_len; i++) {
        if (!xb_lp_is_argon2_b64(s[hash_start + i])) {
            return 0;
        }
    }
    *out_kind = kind;
    return 1;
}

static int xb_lp_verify_argon2(const uint8_t *pw, size_t pw_len,
                               const uint8_t *stored, size_t stored_len) {
    int kind = -1;
    if (!xb_lp_parse_argon2_header(stored, stored_len, &kind)) {
        return 0;
    }
    const XbArgon2Api *api = xb_lp_argon2_api();
    if (!api) {
        return 0;
    }
    char st_buf[XB_LP_MAX_STORED + 1u];
    memcpy(st_buf, stored, stored_len);
    st_buf[stored_len] = '\0';

    const uint8_t *pwd_ptr = pw ? pw : xb_empty_bytes;
    int rc = -1;
    if (kind == 2) {
        rc = api->verify_id(st_buf, pwd_ptr, pw_len);
    } else if (kind == 1) {
        rc = api->verify_i(st_buf, pwd_ptr, pw_len);
    } else if (kind == 0) {
        rc = api->verify_d(st_buf, pwd_ptr, pw_len);
    }
    OPENSSL_cleanse(st_buf, sizeof(st_buf));
    return (rc == XB_LP_ARGON2_OK) ? 1 : 0;
}

static int64_t xb_lp_hash_argon2id(const uint8_t *pw, size_t pw_len,
                                   uint8_t *out, size_t out_cap) {
    if (!out || out_cap < 96u) {
        return -1;
    }
    const XbArgon2Api *api = xb_lp_argon2_api();
    if (!api) {
        return -1;
    }
    size_t need = api->encodedlen(XB_LP_ARGON2_DEFAULT_T,
                                  XB_LP_ARGON2_DEFAULT_M,
                                  XB_LP_ARGON2_DEFAULT_P,
                                  16u, 32u, XB_LP_ARGON2_TYPE_ID);
    char enc_buf[256];
    if (need < 64u || need > sizeof(enc_buf)) {
        return -1;
    }
    uint8_t salt[16];
    if (RAND_bytes(salt, (int)sizeof(salt)) != 1) {
        return -1;
    }
    const uint8_t *pwd_ptr = pw ? pw : xb_empty_bytes;
    int rc = api->hash_encoded(XB_LP_ARGON2_DEFAULT_T,
                               XB_LP_ARGON2_DEFAULT_M,
                               XB_LP_ARGON2_DEFAULT_P,
                               pwd_ptr, pw_len,
                               salt, sizeof(salt),
                               32u, enc_buf, need);
    OPENSSL_cleanse(salt, sizeof(salt));
    if (rc != XB_LP_ARGON2_OK) {
        OPENSSL_cleanse(enc_buf, sizeof(enc_buf));
        return -1;
    }
    size_t elen = strnlen(enc_buf, need);
    int64_t ret = -1;
    if (elen >= 10u && elen <= out_cap && strncmp(enc_buf, "$argon2id$", 10u) == 0) {
        memcpy(out, enc_buf, elen);
        ret = (int64_t)elen;
    }
    OPENSSL_cleanse(enc_buf, sizeof(enc_buf));
    return ret;
}

/* ------------------------------------------------------------------------- */
/* PBKDF2-HMAC-SHA256 (OpenSSL PKCS5_PBKDF2_HMAC)                            */
/* ------------------------------------------------------------------------- */

static int xb_lp_verify_pbkdf2_sha256(const uint8_t *pw, size_t pw_len,
                                      const uint8_t *rest, size_t rest_len) {
    if (rest_len == 0 || rest_len > XB_LP_MAX_STORED || pw_len > XB_LP_MAX_PASSWORD) {
        return 0;
    }
    const uint8_t *d1 = (const uint8_t *)memchr(rest, '$', rest_len);
    if (!d1) {
        return 0;
    }
    size_t rlen = (size_t)(d1 - rest);
    const uint8_t *after1 = d1 + 1u;
    size_t rem1 = rest_len - rlen - 1u;
    const uint8_t *d2 = (const uint8_t *)memchr(after1, '$', rem1);
    if (!d2) {
        return 0;
    }
    size_t salt_len = (size_t)(d2 - after1);
    const uint8_t *b64 = d2 + 1u;
    size_t b64_len = rem1 - salt_len - 1u;
    if (salt_len == 0 || salt_len > XB_LP_MAX_SALT || b64_len == 0 || b64_len > 192u) {
        return 0;
    }
    if (memchr(b64, '$', b64_len) != NULL) {
        return 0;
    }
    uint32_t rounds = 0;
    if (!xb_lp_parse_u32_strict(rest, rlen, &rounds) ||
        rounds == 0u || rounds > XB_LP_MAX_PBKDF2_ROUNDS) {
        return 0;
    }
    uint8_t expected[XB_LP_MAX_PBKDF2_DK];
    size_t expected_len = 0;
    if (!xb_lp_b64_decode_strict(b64, b64_len, expected, sizeof(expected), &expected_len) ||
        expected_len == 0) {
        return 0;
    }
    uint8_t dk[XB_LP_MAX_PBKDF2_DK];
    const char *pwd_ptr = (const char *)(pw ? pw : xb_empty_bytes);
    int rc = PKCS5_PBKDF2_HMAC(pwd_ptr, (int)pw_len,
                               after1, (int)salt_len,
                               (int)rounds, EVP_sha256(),
                               (int)expected_len, dk);
    int ok = (rc == 1 && CRYPTO_memcmp(dk, expected, expected_len) == 0) ? 1 : 0;
    OPENSSL_cleanse(dk, sizeof(dk));
    OPENSSL_cleanse(expected, sizeof(expected));
    return ok;
}

static int64_t xb_lp_hash_pbkdf2_sha256(const uint8_t *pw, size_t pw_len,
                                        uint8_t *out, size_t out_cap) {
    static const char prefix[] = "pbkdf2_sha256$10000$";
    const size_t prefix_len = sizeof(prefix) - 1u; /* 20 */
    const size_t salt_hex_len = 32u;
    const size_t b64_len = 44u;
    const size_t total_len = prefix_len + salt_hex_len + 1u + b64_len; /* 97 */
    if (!out || out_cap < total_len || pw_len > XB_LP_MAX_PASSWORD) {
        return -1;
    }
    uint8_t salt_raw[16];
    uint8_t salt_hex[32];
    if (RAND_bytes(salt_raw, (int)sizeof(salt_raw)) != 1) {
        return -1;
    }
    xb_lp_hex_lower(salt_raw, sizeof(salt_raw), salt_hex);
    OPENSSL_cleanse(salt_raw, sizeof(salt_raw));

    uint8_t dk[32];
    const char *pwd_ptr = (const char *)(pw ? pw : xb_empty_bytes);
    int rc = PKCS5_PBKDF2_HMAC(pwd_ptr, (int)pw_len,
                               salt_hex, (int)sizeof(salt_hex),
                               (int)XB_LP_PBKDF2_DEFAULT_ROUNDS, EVP_sha256(),
                               (int)sizeof(dk), dk);
    if (rc != 1) {
        OPENSSL_cleanse(salt_hex, sizeof(salt_hex));
        OPENSSL_cleanse(dk, sizeof(dk));
        return -1;
    }
    uint8_t b64[48];
    int blen = EVP_EncodeBlock(b64, dk, (int)sizeof(dk));
    OPENSSL_cleanse(dk, sizeof(dk));
    if (blen != (int)b64_len) {
        OPENSSL_cleanse(salt_hex, sizeof(salt_hex));
        OPENSSL_cleanse(b64, sizeof(b64));
        return -1;
    }
    size_t pos = 0;
    memcpy(out + pos, prefix, prefix_len);
    pos += prefix_len;
    memcpy(out + pos, salt_hex, salt_hex_len);
    pos += salt_hex_len;
    out[pos++] = '$';
    memcpy(out + pos, b64, b64_len);
    pos += b64_len;

    OPENSSL_cleanse(salt_hex, sizeof(salt_hex));
    OPENSSL_cleanse(b64, sizeof(b64));
    return (int64_t)pos;
}

/* ------------------------------------------------------------------------- */
/* AuthMe / LimboAuth / nLogin / legacy SHA and MD5 (OpenSSL EVP digests)    */
/* ------------------------------------------------------------------------- */

/* Computes digest(hex_lower(digest(pw)) || salt) and compares constant-time. */
static int xb_lp_check_double_salted(const EVP_MD *md, size_t dlen,
                                     const uint8_t *pw, size_t pw_len,
                                     const uint8_t *salt, size_t salt_len,
                                     const uint8_t *expected, size_t expected_len) {
    if (dlen == 0 || dlen > 64u || salt_len == 0 || salt_len > XB_LP_MAX_SALT) {
        return 0;
    }
    uint8_t inner_raw[64];
    if (xb_digest(md, pw, pw_len, inner_raw, sizeof(inner_raw)) != (int)dlen) {
        return 0;
    }
    uint8_t buf[128u + XB_LP_MAX_SALT];
    xb_lp_hex_lower(inner_raw, dlen, buf);
    OPENSSL_cleanse(inner_raw, sizeof(inner_raw));
    memcpy(buf + dlen * 2u, salt, salt_len);

    uint8_t outer_raw[64];
    int ok = 0;
    if (xb_digest(md, buf, dlen * 2u + salt_len, outer_raw, sizeof(outer_raw)) == (int)dlen) {
        ok = xb_lp_ct_eq_hex_ci(outer_raw, dlen, expected, expected_len);
    }
    OPENSSL_cleanse(buf, sizeof(buf));
    OPENSSL_cleanse(outer_raw, sizeof(outer_raw));
    return ok;
}

/* Computes digest(pw || salt) and compares constant-time. */
static int xb_lp_check_single_salted(const EVP_MD *md, size_t dlen,
                                     const uint8_t *pw, size_t pw_len,
                                     const uint8_t *salt, size_t salt_len,
                                     const uint8_t *expected, size_t expected_len) {
    if (dlen == 0 || dlen > 64u || pw_len > XB_LP_MAX_PASSWORD ||
        salt_len == 0 || salt_len > XB_LP_MAX_SALT) {
        return 0;
    }
    uint8_t buf[XB_LP_MAX_PASSWORD + XB_LP_MAX_SALT];
    if (pw_len > 0) {
        memcpy(buf, pw, pw_len);
    }
    memcpy(buf + pw_len, salt, salt_len);

    uint8_t digest_raw[64];
    int ok = 0;
    if (xb_digest(md, buf, pw_len + salt_len, digest_raw, sizeof(digest_raw)) == (int)dlen) {
        ok = xb_lp_ct_eq_hex_ci(digest_raw, dlen, expected, expected_len);
    }
    OPENSSL_cleanse(buf, sizeof(buf));
    OPENSSL_cleanse(digest_raw, sizeof(digest_raw));
    return ok;
}

static int64_t xb_lp_hash_authme_sha256(const uint8_t *pw, size_t pw_len,
                                        uint8_t *out, size_t out_cap) {
    /* $SHA$<16-hex-salt>$<64-hex-digest> = 86 bytes */
    const size_t total_len = 5u + 16u + 1u + 64u;
    if (!out || out_cap < total_len) {
        return -1;
    }
    uint8_t salt_raw[8];
    uint8_t salt_hex[16];
    if (RAND_bytes(salt_raw, (int)sizeof(salt_raw)) != 1) {
        return -1;
    }
    xb_lp_hex_lower(salt_raw, sizeof(salt_raw), salt_hex);
    OPENSSL_cleanse(salt_raw, sizeof(salt_raw));

    uint8_t inner_raw[32];
    if (xb_digest(EVP_sha256(), pw, pw_len, inner_raw, sizeof(inner_raw)) != 32) {
        OPENSSL_cleanse(salt_hex, sizeof(salt_hex));
        return -1;
    }
    uint8_t buf[64u + 16u];
    xb_lp_hex_lower(inner_raw, 32u, buf);
    OPENSSL_cleanse(inner_raw, sizeof(inner_raw));
    memcpy(buf + 64u, salt_hex, 16u);

    uint8_t outer_raw[32];
    if (xb_digest(EVP_sha256(), buf, sizeof(buf), outer_raw, sizeof(outer_raw)) != 32) {
        OPENSSL_cleanse(buf, sizeof(buf));
        OPENSSL_cleanse(salt_hex, sizeof(salt_hex));
        return -1;
    }
    OPENSSL_cleanse(buf, sizeof(buf));

    memcpy(out, "$SHA$", 5u);
    memcpy(out + 5u, salt_hex, 16u);
    out[21u] = '$';
    xb_lp_hex_lower(outer_raw, 32u, out + 22u);

    OPENSSL_cleanse(salt_hex, sizeof(salt_hex));
    OPENSSL_cleanse(outer_raw, sizeof(outer_raw));
    return (int64_t)total_len;
}

static int xb_lp_verify_authme_sha256(const uint8_t *pw, size_t pw_len,
                                      const uint8_t *rest, size_t rest_len) {
    const uint8_t *d = (const uint8_t *)memchr(rest, '$', rest_len);
    if (!d) {
        return 0;
    }
    const uint8_t *p1 = rest;
    size_t p1_len = (size_t)(d - rest);
    const uint8_t *p2 = d + 1u;
    size_t p2_len = rest_len - p1_len - 1u;
    if (p1_len == 0 || p2_len == 0 || memchr(p2, '$', p2_len) != NULL) {
        return 0;
    }
    int ok = xb_lp_check_double_salted(EVP_sha256(), 32u, pw, pw_len, p1, p1_len, p2, p2_len);
    if (p1_len == 64u && p2_len < 64u) {
        ok |= xb_lp_check_double_salted(EVP_sha256(), 32u, pw, pw_len, p2, p2_len, p1, p1_len);
    }
    return ok ? 1 : 0;
}

static int xb_lp_verify_sha256_prefixed(const uint8_t *pw, size_t pw_len,
                                        const uint8_t *rest, size_t rest_len) {
    const uint8_t *at = (const uint8_t *)memchr(rest, '@', rest_len);
    const uint8_t *salt = NULL;
    size_t salt_len = 0;
    const uint8_t *expected = NULL;
    size_t expected_len = 0;
    if (at) {
        expected = rest;
        expected_len = (size_t)(at - rest);
        salt = at + 1u;
        salt_len = rest_len - expected_len - 1u;
    } else {
        const uint8_t *d = (const uint8_t *)memchr(rest, '$', rest_len);
        if (!d) {
            return 0;
        }
        const uint8_t *a = rest;
        size_t alen = (size_t)(d - rest);
        const uint8_t *b = d + 1u;
        size_t blen = rest_len - alen - 1u;
        if (alen == 64u) {
            salt = b;
            salt_len = blen;
            expected = a;
            expected_len = alen;
        } else {
            salt = a;
            salt_len = alen;
            expected = b;
            expected_len = blen;
        }
    }
    int ok = xb_lp_check_double_salted(EVP_sha256(), 32u, pw, pw_len,
                                       salt, salt_len, expected, expected_len);
    ok |= xb_lp_check_single_salted(EVP_sha256(), 32u, pw, pw_len,
                                    salt, salt_len, expected, expected_len);
    return ok ? 1 : 0;
}

static int xb_lp_verify_sha512_prefixed(const uint8_t *pw, size_t pw_len,
                                        const uint8_t *rest, size_t rest_len) {
    const uint8_t *sep = (const uint8_t *)memchr(rest, '@', rest_len);
    if (!sep) {
        sep = (const uint8_t *)memchr(rest, '$', rest_len);
    }
    if (!sep) {
        return 0;
    }
    const uint8_t *a = rest;
    size_t alen = (size_t)(sep - rest);
    const uint8_t *b = sep + 1u;
    size_t blen = rest_len - alen - 1u;
    const uint8_t *salt = a;
    size_t salt_len = alen;
    const uint8_t *expected = b;
    size_t expected_len = blen;
    if (alen == 128u && blen < 128u) {
        salt = b;
        salt_len = blen;
        expected = a;
        expected_len = alen;
    }
    int ok = xb_lp_check_single_salted(EVP_sha512(), 64u, pw, pw_len,
                                       salt, salt_len, expected, expected_len);
    ok |= xb_lp_check_double_salted(EVP_sha512(), 64u, pw, pw_len,
                                    salt, salt_len, expected, expected_len);
    return ok ? 1 : 0;
}

static int xb_lp_verify_md5_prefixed(const uint8_t *pw, size_t pw_len,
                                     const uint8_t *rest, size_t rest_len) {
    const uint8_t *d = (const uint8_t *)memchr(rest, '$', rest_len);
    if (!d) {
        return 0;
    }
    const uint8_t *salt = rest;
    size_t salt_len = (size_t)(d - rest);
    const uint8_t *expected = d + 1u;
    size_t expected_len = rest_len - salt_len - 1u;
    return xb_lp_check_double_salted(EVP_md5(), 16u, pw, pw_len,
                                     salt, salt_len, expected, expected_len);
}

static int xb_lp_verify_plain_hex(const uint8_t *pw, size_t pw_len,
                                  const uint8_t *stored, size_t stored_len) {
    const EVP_MD *md = NULL;
    size_t dlen = 0;
    if (stored_len == 64u) {
        md = EVP_sha256();
        dlen = 32u;
    } else if (stored_len == 128u) {
        md = EVP_sha512();
        dlen = 64u;
    } else if (stored_len == 40u) {
        md = EVP_sha1();
        dlen = 20u;
    } else if (stored_len == 32u) {
        md = EVP_md5();
        dlen = 16u;
    } else {
        return 0;
    }
    uint8_t digest[64];
    int ok = 0;
    if (xb_digest(md, pw, pw_len, digest, sizeof(digest)) == (int)dlen) {
        ok = xb_lp_ct_eq_hex_ci(digest, dlen, stored, stored_len);
    }
    OPENSSL_cleanse(digest, sizeof(digest));
    return ok;
}

/* ------------------------------------------------------------------------- */
/* RFC 6238 TOTP (HMAC-SHA1 via OpenSSL, constant-time window check)         */
/* ------------------------------------------------------------------------- */

static int xb_lp_base32_decode(const uint8_t *in, size_t in_len,
                               uint8_t *out, size_t out_cap,
                               size_t *out_len) {
    if (!in || !out || !out_len || in_len == 0 || in_len > XB_LP_MAX_TOTP_SECRET_B32) {
        return 0;
    }
    uint32_t acc = 0;
    uint32_t bits = 0;
    size_t pos = 0;
    for (size_t i = 0; i < in_len; i++) {
        uint8_t c = in[i];
        uint32_t val = 0;
        if (c >= 'A' && c <= 'Z') {
            val = (uint32_t)(c - 'A');
        } else if (c >= 'a' && c <= 'z') {
            val = (uint32_t)(c - 'a');
        } else if (c >= '2' && c <= '7') {
            val = (uint32_t)(c - '2') + 26u;
        } else if (c == '=' || c == ' ' || c == '-' || c == '\t' || c == '\r' || c == '\n') {
            continue;
        } else {
            OPENSSL_cleanse(out, pos);
            return 0;
        }
        acc = (acc << 5) | val;
        bits += 5u;
        if (bits >= 8u) {
            bits -= 8u;
            if (pos >= out_cap) {
                OPENSSL_cleanse(out, pos);
                return 0;
            }
            out[pos++] = (uint8_t)((acc >> bits) & 0xffu);
        }
    }
    if (pos == 0) {
        return 0;
    }
    *out_len = pos;
    return 1;
}

static int xb_lp_verify_totp(const uint8_t *secret_b32, size_t secret_len,
                             const uint8_t *param, size_t param_len) {
    /* param = 8-byte big-endian u64 unix_secs || code ASCII bytes */
    if (secret_len == 0 || secret_len > XB_LP_MAX_TOTP_SECRET_B32) {
        return 0;
    }
    if (param_len < 9u || param_len > 8u + XB_LP_MAX_TOTP_CODE) {
        return 0;
    }
    uint64_t unix_secs = 0;
    for (size_t i = 0; i < 8u; i++) {
        unix_secs = (unix_secs << 8) | (uint64_t)param[i];
    }
    const uint8_t *code = param + 8u;
    size_t code_len = param_len - 8u;
    uint8_t digits[6];
    size_t dpos = 0;
    for (size_t i = 0; i < code_len; i++) {
        uint8_t c = code[i];
        if (c >= '0' && c <= '9') {
            if (dpos >= 6u) {
                OPENSSL_cleanse(digits, sizeof(digits));
                return 0;
            }
            digits[dpos++] = c;
        } else if (c == ' ' || c == '-' || c == '\t') {
            continue;
        } else {
            OPENSSL_cleanse(digits, sizeof(digits));
            return 0;
        }
    }
    if (dpos != 6u) {
        OPENSSL_cleanse(digits, sizeof(digits));
        return 0;
    }

    uint8_t secret_raw[XB_LP_MAX_TOTP_SECRET_RAW];
    size_t raw_len = 0;
    if (!xb_lp_base32_decode(secret_b32, secret_len, secret_raw, sizeof(secret_raw), &raw_len)) {
        OPENSSL_cleanse(digits, sizeof(digits));
        return 0;
    }

    uint64_t step = unix_secs / 30u;
    uint64_t lo = step > 0u ? step - 1u : 0u;
    uint64_t hi = step < UINT64_MAX ? step + 1u : UINT64_MAX;
    int matched = 0;
    for (uint64_t ctr = lo; ; ctr++) {
        uint8_t ctr_be[8];
        uint64_t tmp = ctr;
        for (int i = 7; i >= 0; i--) {
            ctr_be[i] = (uint8_t)(tmp & 0xffu);
            tmp >>= 8;
        }
        uint8_t mac[20];
        if (xb_hmac_sha1(secret_raw, raw_len, ctr_be, sizeof(ctr_be), mac, sizeof(mac)) == 20) {
            size_t off = (size_t)(mac[19] & 0x0fu);
            uint32_t bin = (((uint32_t)mac[off] & 0x7fu) << 24) |
                           ((uint32_t)mac[off + 1u] << 16) |
                           ((uint32_t)mac[off + 2u] << 8) |
                           (uint32_t)mac[off + 3u];
            uint32_t num = bin % 1000000u;
            uint8_t cand[6];
            for (int i = 5; i >= 0; i--) {
                cand[i] = (uint8_t)('0' + (num % 10u));
                num /= 10u;
            }
            matched |= (CRYPTO_memcmp(cand, digits, 6u) == 0 ? 1 : 0);
            OPENSSL_cleanse(cand, sizeof(cand));
        }
        OPENSSL_cleanse(mac, sizeof(mac));
        if (ctr == hi) {
            break;
        }
    }

    OPENSSL_cleanse(secret_raw, sizeof(secret_raw));
    OPENSSL_cleanse(digits, sizeof(digits));
    return matched ? 1 : 0;
}

/* ------------------------------------------------------------------------- */
/* Dispatch helpers and exported FFI entry point                             */
/* ------------------------------------------------------------------------- */

static int xb_lp_verify_dispatch(const uint8_t *pw, size_t pw_len,
                                 const uint8_t *stored, size_t stored_len) {
    if (pw_len > XB_LP_MAX_PASSWORD || stored_len > XB_LP_MAX_STORED) {
        return 0;
    }
    const uint8_t *st = stored ? stored : xb_empty_bytes;
    size_t st_len = stored_len;
    xb_lp_trim(&st, &st_len);
    if (st_len == 0) {
        return 0;
    }

    if (xb_lp_starts_with(st, st_len, "$argon2")) {
        return xb_lp_verify_argon2(pw, pw_len, st, st_len);
    }
    if (xb_lp_starts_with(st, st_len, "$2a$") ||
        xb_lp_starts_with(st, st_len, "$2b$") ||
        xb_lp_starts_with(st, st_len, "$2y$") ||
        xb_lp_starts_with(st, st_len, "$2x$")) {
        return xb_lp_verify_bcrypt(pw, pw_len, st, st_len);
    }
    if (xb_lp_starts_with(st, st_len, "$SHA$")) {
        return xb_lp_verify_authme_sha256(pw, pw_len, st + 5u, st_len - 5u);
    }
    if (xb_lp_starts_with(st, st_len, "$SHA256$")) {
        return xb_lp_verify_sha256_prefixed(pw, pw_len, st + 8u, st_len - 8u);
    }
    if (xb_lp_starts_with(st, st_len, "$SHA512$")) {
        return xb_lp_verify_sha512_prefixed(pw, pw_len, st + 8u, st_len - 8u);
    }
    if (xb_lp_starts_with(st, st_len, "$MD5$")) {
        return xb_lp_verify_md5_prefixed(pw, pw_len, st + 5u, st_len - 5u);
    }
    if (xb_lp_starts_with(st, st_len, "pbkdf2_sha256$")) {
        return xb_lp_verify_pbkdf2_sha256(pw, pw_len, st + 14u, st_len - 14u);
    }
    if (xb_lp_starts_with(st, st_len, "$pbkdf2-sha256$")) {
        return xb_lp_verify_pbkdf2_sha256(pw, pw_len, st + 15u, st_len - 15u);
    }
    return xb_lp_verify_plain_hex(pw, pw_len, st, st_len);
}

static int64_t xb_lp_hash_resolved(int scheme, const uint8_t *pw, size_t pw_len,
                                   uint8_t *out, size_t out_cap) {
    if (pw_len > XB_LP_MAX_PASSWORD) {
        return -1;
    }
    if (scheme == XB_LP_SCHEME_AUTHME_SHA256) {
        return xb_lp_hash_authme_sha256(pw, pw_len, out, out_cap);
    }
    if (scheme == XB_LP_SCHEME_BCRYPT) {
        return xb_lp_hash_bcrypt(pw, pw_len, out, out_cap);
    }
    if (scheme == XB_LP_SCHEME_ARGON2ID) {
        return xb_lp_hash_argon2id(pw, pw_len, out, out_cap);
    }
    if (scheme == XB_LP_SCHEME_PBKDF2_SHA256) {
        return xb_lp_hash_pbkdf2_sha256(pw, pw_len, out, out_cap);
    }
    return -1;
}

static int64_t xb_lp_random_hash(int scheme, uint8_t *out, size_t out_cap) {
    if (scheme == XB_LP_SCHEME_UNKNOWN) {
        return -1;
    }
    uint8_t raw[24];
    if (RAND_bytes(raw, (int)sizeof(raw)) != 1) {
        return -1;
    }
    /* 24 bytes is an exact multiple of 3 -> 32 URL-safe Base64 chars, no padding. */
    uint8_t pw[33];
    int elen = EVP_EncodeBlock(pw, raw, (int)sizeof(raw));
    OPENSSL_cleanse(raw, sizeof(raw));
    if (elen != 32) {
        OPENSSL_cleanse(pw, sizeof(pw));
        return -1;
    }
    for (int i = 0; i < 32; i++) {
        if (pw[i] == '+') pw[i] = '-';
        else if (pw[i] == '/') pw[i] = '_';
    }
    int64_t ret = xb_lp_hash_resolved(scheme, pw, 32u, out, out_cap);
    OPENSSL_cleanse(pw, sizeof(pw));
    return ret;
}

int64_t xb_login_password(uint64_t op,
                          const uint8_t *data, size_t data_len,
                          const uint8_t *param, size_t param_len,
                          uint8_t *out, size_t out_cap) {
    if ((data_len > 0 && !data) || (param_len > 0 && !param) || (out_cap > 0 && !out)) {
        return -1;
    }
    const uint8_t *d = data ? data : xb_empty_bytes;
    const uint8_t *p = param ? param : xb_empty_bytes;

    if (op == XB_LP_OP_VERIFY) {
        return (int64_t)xb_lp_verify_dispatch(d, data_len, p, param_len);
    }
    if (op == XB_LP_OP_HASH) {
        int scheme = xb_lp_resolve_scheme(p, param_len);
        return xb_lp_hash_resolved(scheme, d, data_len, out, out_cap);
    }
    if (op == XB_LP_OP_RANDOM_HASH) {
        int scheme = xb_lp_resolve_scheme(p, param_len);
        return xb_lp_random_hash(scheme, out, out_cap);
    }
    if (op == XB_LP_OP_TOTP_CHECK) {
        return (int64_t)xb_lp_verify_totp(d, data_len, p, param_len);
    }
    return -1;
}
