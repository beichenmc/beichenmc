/*
 * xb_ossl.c — thin AWS-LC shim for xbeichen-proxy.
 *
 * Platform bindings for AWS-LC, password libraries and the database driver.
 * Account policy, SQL, and login state live in Blood.
 *
 * All functions returning lengths return a negative value on failure.  Every
 * caller-supplied length is bounded before use, and every allocation is
 * cleaned up on all paths.
 */

#ifndef _WIN32
#ifndef _POSIX_C_SOURCE
#define _POSIX_C_SOURCE 200809L
#endif
#endif

/* Prevent macros from embedding __FILE__ build paths where supported. */
#ifndef OPENSSL_NO_FILENAMES
#define OPENSSL_NO_FILENAMES 1
#endif

#ifdef _WIN32
#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#ifndef NOMINMAX
#define NOMINMAX
#endif
#include <winsock2.h>
#include <ws2tcpip.h>
#include <windows.h>
#include <wincrypt.h>
/* Clear WinCrypt macros that collide with AWS-LC type declarations. */
#undef X509_NAME
#undef X509_EXTENSIONS
#undef PKCS7_SIGNER_INFO
#undef OCSP_REQUEST
#undef OCSP_RESPONSE
#endif

#include <openssl/base.h>
#include <openssl/base64.h>
#include <openssl/bio.h>
#include <openssl/bn.h>
#include <openssl/crypto.h>
#include <openssl/curve25519.h>
#include <openssl/digest.h>
#include <openssl/ec.h>
#include <openssl/ec_key.h>
#include <openssl/ecdsa.h>
#include <openssl/err.h>
#include <openssl/evp.h>
#include <openssl/hkdf.h>
#include <openssl/hmac.h>
#include <openssl/mem.h>
#include <openssl/objects.h>
#include <openssl/pem.h>
#include <openssl/rand.h>
#include <openssl/rsa.h>
#include <openssl/ssl.h>
#include <openssl/tls1.h>
#include <openssl/x509.h>
#include <openssl/x509_vfy.h>
#include <openssl/x509v3.h>

#ifndef OPENSSL_IS_AWSLC
#error "xb_ossl requires AWS-LC headers"
#endif
#ifndef BORINGSSL_PREFIX
#error "xb_ossl requires symbol-prefixed AWS-LC headers"
#endif
#ifdef OPENSSL_NO_THREADS
#error "xb_ossl requires AWS-LC built with thread support"
#endif

#ifdef _WIN32
#include <errno.h>
#include <limits.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#define strcasecmp _stricmp
#define strncasecmp _strnicmp

typedef SOCKET xb_sock_t;
#define XB_INVALID_SOCK INVALID_SOCKET
#define xb_sock_valid(s) ((s) != INVALID_SOCKET)
#define xb_sock_close(s) closesocket(s)

static INIT_ONCE g_xb_ossl_wsa_once = INIT_ONCE_STATIC_INIT;
static int g_xb_ossl_wsa_ok = 0;

static BOOL CALLBACK xb_ossl_wsa_init_cb(PINIT_ONCE once, PVOID param, PVOID *ctx) {
    (void)once;
    (void)param;
    (void)ctx;
    WSADATA wsa;
    if (WSAStartup(MAKEWORD(2, 2), &wsa) == 0) {
        g_xb_ossl_wsa_ok = 1;
    }
    return TRUE;
}

static int xb_wsa_ensure(void) {
    (void)InitOnceExecuteOnce(&g_xb_ossl_wsa_once, xb_ossl_wsa_init_cb, NULL, NULL);
    return g_xb_ossl_wsa_ok;
}
#else
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netdb.h>
#include <netinet/in.h>
#include <poll.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <time.h>
#include <unistd.h>

typedef int xb_sock_t;
#define XB_INVALID_SOCK (-1)
#define xb_sock_valid(s) ((s) >= 0)
#define xb_sock_close(s) close(s)

static int xb_wsa_ensure(void) {
    return 1;
}
#endif

#define XB_MAX_INPUT (16u * 1024u * 1024u)
#define XB_MAX_RANDOM (1024u * 1024u)
#define XB_MAX_DER 4096u
#define XB_MAX_CRYPT (16u * 1024u * 1024u)
#define XB_MAX_HTTPS_LIMIT (8u * 1024u * 1024u)
#define XB_MAX_PATH 2048u
#define XB_MAX_HOST 253u
#define XB_MAX_HTTP_HEADER 16384u
#define XB_MAX_TLS_BUF (256u * 1024u)
#define XB_MAX_APP_DATA 16384u
#define XB_HTTPS_DEADLINE_MS 10000u
#define XB_TCP_CONNECT_TIMEOUT_MS 5000u

static const uint8_t xb_empty_bytes[1] = {0};

/* ------------------------------------------------------------------------- */
/* Bounded opaque handles: a fixed slot table with generation stamps so a    */
/* stale or double-freed handle is rejected instead of dereferenced.         */
/* ------------------------------------------------------------------------- */

typedef struct XbSlot {
    void *ptr;
    uint32_t gen;
    uint8_t used;
} XbSlot;

typedef struct XbTable {
    XbSlot *slots;
    size_t cap;
    uint32_t gen;
} XbTable;

static atomic_flag xb_table_lock = ATOMIC_FLAG_INIT;

static void xb_table_acquire(void) {
    while (atomic_flag_test_and_set_explicit(&xb_table_lock, memory_order_acquire)) {
    }
}

static void xb_table_release(void) {
    atomic_flag_clear_explicit(&xb_table_lock, memory_order_release);
}

static uint64_t xb_table_add(XbTable *t, void *ptr) {
    if (!t || !t->slots || !ptr) return 0;
    uint64_t out = 0;
    xb_table_acquire();
    for (size_t i = 0; i < t->cap; i++) {
        if (!t->slots[i].used) {
            uint32_t g = t->gen + 1u;
            if (g == 0u) g = 1u;
            t->gen = g;
            t->slots[i].ptr = ptr;
            t->slots[i].gen = g;
            t->slots[i].used = 1u;
            out = ((uint64_t)g << 16) | (uint64_t)(i + 1u);
            break;
        }
    }
    xb_table_release();
    return out;
}

static void *xb_table_get(XbTable *t, uint64_t handle) {
    if (!t || !t->slots || handle == 0) return NULL;
    uint64_t low = handle & 0xffffu;
    uint32_t g = (uint32_t)(handle >> 16);
    if (low == 0 || g == 0) return NULL;
    size_t idx = (size_t)(low - 1u);
    void *ptr = NULL;
    xb_table_acquire();
    if (idx < t->cap && t->slots[idx].used && t->slots[idx].gen == g) {
        ptr = t->slots[idx].ptr;
    }
    xb_table_release();
    return ptr;
}

static void *xb_table_take(XbTable *t, uint64_t handle) {
    if (!t || !t->slots || handle == 0) return NULL;
    uint64_t low = handle & 0xffffu;
    uint32_t g = (uint32_t)(handle >> 16);
    if (low == 0 || g == 0) return NULL;
    size_t idx = (size_t)(low - 1u);
    void *ptr = NULL;
    xb_table_acquire();
    if (idx < t->cap && t->slots[idx].used && t->slots[idx].gen == g) {
        ptr = t->slots[idx].ptr;
        t->slots[idx].ptr = NULL;
        t->slots[idx].used = 0u;
    }
    xb_table_release();
    return ptr;
}

#define XB_MAX_KEY_HANDLES 64u
#define XB_MAX_CIPHER_HANDLES 64u
#define XB_MAX_TLS_SERVER_HANDLES 32u
#define XB_MAX_TLS_CONN_HANDLES 64u
#define XB_MAX_TLS_MATERIAL_HANDLES 8u

static XbSlot xb_key_slots[XB_MAX_KEY_HANDLES];
static XbTable xb_key_table = { xb_key_slots, XB_MAX_KEY_HANDLES, 1u };
static XbSlot xb_cipher_slots[XB_MAX_CIPHER_HANDLES];
static XbTable xb_cipher_table = { xb_cipher_slots, XB_MAX_CIPHER_HANDLES, 1u };
static XbSlot xb_tls_server_slots[XB_MAX_TLS_SERVER_HANDLES];
static XbTable xb_tls_server_table = { xb_tls_server_slots, XB_MAX_TLS_SERVER_HANDLES, 1u };
static XbSlot xb_tls_conn_slots[XB_MAX_TLS_CONN_HANDLES];
static XbTable xb_tls_conn_table = { xb_tls_conn_slots, XB_MAX_TLS_CONN_HANDLES, 1u };
static XbSlot xb_tls_material_slots[XB_MAX_TLS_MATERIAL_HANDLES];
static XbTable xb_tls_material_table = { xb_tls_material_slots, XB_MAX_TLS_MATERIAL_HANDLES, 1u };

static uint64_t xb_now_ms(void) {
#ifdef _WIN32
    LARGE_INTEGER freq;
    LARGE_INTEGER counter;
    if (!QueryPerformanceFrequency(&freq) || freq.QuadPart <= 0) {
        return 0;
    }
    if (!QueryPerformanceCounter(&counter) || counter.QuadPart < 0) {
        return 0;
    }
    uint64_t f = (uint64_t)freq.QuadPart;
    uint64_t c = (uint64_t)counter.QuadPart;
    uint64_t sec = c / f;
    uint64_t rem = c % f;
    return sec * 1000u + (rem * 1000u) / f;
#else
    struct timespec ts;
    if (clock_gettime(CLOCK_MONOTONIC, &ts) != 0) {
        return 0;
    }
    return (uint64_t)ts.tv_sec * 1000u + (uint64_t)ts.tv_nsec / 1000000u;
#endif
}

static int xb_digest(const EVP_MD *md, const uint8_t *data, size_t len,
                     uint8_t *out, size_t cap) {
    if (!md || !out) return -1;
    if (len > XB_MAX_INPUT) return -1;
    if (len > 0 && !data) return -1;
    size_t need = EVP_MD_size(md);
    if (need == 0 || cap < need) return -1;
    EVP_MD_CTX *ctx = EVP_MD_CTX_new();
    if (!ctx) return -1;
    unsigned int outl = 0;
    int ok = 0;
    if (EVP_DigestInit_ex(ctx, md, NULL) == 1 &&
        EVP_DigestUpdate(ctx, data ? data : xb_empty_bytes, len) == 1 &&
        EVP_DigestFinal_ex(ctx, out, &outl) == 1) {
        ok = 1;
    }
    EVP_MD_CTX_free(ctx);
    ERR_clear_error();
    return ok ? (int)outl : -1;
}

/* ------------------------------------------------------------------------- */
/* Hashes, MAC, HKDF, random                                                 */
/* ------------------------------------------------------------------------- */

int64_t xb_random(uint64_t n, uint8_t *out, size_t cap) {
    if (n > cap || n > XB_MAX_RANDOM) return -1;
    if (n == 0) return 0;
    if (!out) return -1;
    if (RAND_bytes(out, (size_t)n) != 1) {
        OPENSSL_cleanse(out, (size_t)n);
        ERR_clear_error();
        return -1;
    }
    ERR_clear_error();
    return (int64_t)n;
}

int64_t xb_sha1(const uint8_t *data, size_t len, uint8_t *out, size_t cap) {
    return xb_digest(EVP_sha1(), data, len, out, cap);
}

int64_t xb_sha256(const uint8_t *data, size_t len, uint8_t *out, size_t cap) {
    return xb_digest(EVP_sha256(), data, len, out, cap);
}

int64_t xb_md5(const uint8_t *data, size_t len, uint8_t *out, size_t cap) {
    return xb_digest(EVP_md5(), data, len, out, cap);
}

static int64_t xb_hmac_digest(const EVP_MD *md, size_t want_len,
                              const uint8_t *key, size_t key_len,
                              const uint8_t *data, size_t data_len,
                              uint8_t *out, size_t cap) {
    if (!md || !out || cap < want_len || EVP_MD_size(md) != want_len) return -1;
    if (key_len > XB_MAX_INPUT || data_len > XB_MAX_INPUT) return -1;
    if (key_len > 0 && !key) return -1;
    if (data_len > 0 && !data) return -1;
    unsigned int outl = 0;
    uint8_t *res = HMAC(md, key ? key : xb_empty_bytes, key_len,
                        data ? data : xb_empty_bytes, data_len,
                        out, &outl);
    if (!res || (size_t)outl != want_len) {
        OPENSSL_cleanse(out, want_len);
        ERR_clear_error();
        return -1;
    }
    ERR_clear_error();
    return (int64_t)outl;
}

int64_t xb_hmac_sha256(const uint8_t *key, size_t key_len,
                       const uint8_t *data, size_t data_len,
                       uint8_t *out, size_t cap) {
    return xb_hmac_digest(EVP_sha256(), 32u, key, key_len, data, data_len, out, cap);
}

int64_t xb_hmac_sha1(const uint8_t *key, size_t key_len,
                     const uint8_t *data, size_t data_len,
                     uint8_t *out, size_t cap) {
    return xb_hmac_digest(EVP_sha1(), 20u, key, key_len, data, data_len, out, cap);
}

int64_t xb_hkdf_sha256(const uint8_t *salt, size_t salt_len,
                       const uint8_t *ikm, size_t ikm_len,
                       const uint8_t *info, size_t info_len,
                       uint64_t out_len, uint8_t *out, size_t cap) {
    if (out_len == 0 || out_len > cap || out_len > 1024u) return -1;
    if (!out) return -1;
    if (salt_len > XB_MAX_INPUT || ikm_len > XB_MAX_INPUT || info_len > XB_MAX_INPUT) return -1;
    if ((salt_len > 0 && !salt) || (ikm_len > 0 && !ikm) || (info_len > 0 && !info)) return -1;
    int ok = HKDF(out, (size_t)out_len, EVP_sha256(),
                  ikm ? ikm : xb_empty_bytes, ikm_len,
                  salt ? salt : xb_empty_bytes, salt_len,
                  info ? info : xb_empty_bytes, info_len);
    if (ok != 1) {
        OPENSSL_cleanse(out, (size_t)out_len);
        ERR_clear_error();
        return -1;
    }
    ERR_clear_error();
    return (int64_t)out_len;
}

int64_t xb_equal(const uint8_t *a, size_t alen, const uint8_t *b, size_t blen) {
    if (alen != blen) return 0;
    if (alen == 0) return 1;
    if (!a || !b) return 0;
    return CRYPTO_memcmp(a, b, alen) == 0 ? 1 : 0;
}

static char xb_hex_nibble(uint8_t n) {
    return (char)(n < 10 ? ('0' + n) : ('a' + (n - 10)));
}

int64_t xb_server_hash(const uint8_t *data, size_t len, uint8_t *out, size_t cap) {
    if (!out || cap < 41u) return -1;
    uint8_t d[20];
    if (xb_digest(EVP_sha1(), data, len, d, sizeof(d)) != 20) return -1;
    int negative = (d[0] & 0x80u) != 0;
    if (negative) {
        int carry = 1;
        for (int i = 19; i >= 0; i--) {
            d[i] = (uint8_t)~d[i];
            if (carry) {
                unsigned v = (unsigned)d[i] + 1u;
                d[i] = (uint8_t)v;
                carry = (v > 0xffu);
            }
        }
    }
    size_t pos = 0;
    if (negative) out[pos++] = '-';
    int started = 0;
    for (int i = 0; i < 20; i++) {
        uint8_t hi = (uint8_t)(d[i] >> 4);
        uint8_t lo = (uint8_t)(d[i] & 0x0fu);
        if (started || hi != 0) {
            out[pos++] = (uint8_t)xb_hex_nibble(hi);
            started = 1;
        }
        if (started || lo != 0) {
            out[pos++] = (uint8_t)xb_hex_nibble(lo);
            started = 1;
        }
    }
    if (!started) out[pos++] = '0';
    return (int64_t)pos;
}

/* ------------------------------------------------------------------------- */
/* Asymmetric keys                                                           */
/* ------------------------------------------------------------------------- */

enum {
    XB_KEY_RSA = 1,
    XB_KEY_P384 = 2,
    XB_KEY_X25519 = 3
};

typedef struct XbKey {
    EVP_PKEY *pkey;
    int kind;
} XbKey;

static XbKey *xb_key_of(uint64_t handle) {
    XbKey *k = (XbKey *)xb_table_get(&xb_key_table, handle);
    if (!k || !k->pkey) return NULL;
    return k;
}

static uint64_t xb_key_add(EVP_PKEY *pkey, int kind) {
    XbKey *k = (XbKey *)calloc(1, sizeof(*k));
    if (!k) {
        EVP_PKEY_free(pkey);
        return 0;
    }
    k->pkey = pkey;
    k->kind = kind;
    uint64_t h = xb_table_add(&xb_key_table, k);
    if (h == 0) {
        EVP_PKEY_free(pkey);
        OPENSSL_cleanse(k, sizeof(*k));
        free(k);
        return 0;
    }
    return h;
}

static EVP_PKEY *xb_ec_keygen(int curve_nid) {
    EC_KEY *ec = EC_KEY_new_by_curve_name(curve_nid);
    if (!ec) {
        ERR_clear_error();
        return NULL;
    }
    if (EC_KEY_generate_key(ec) != 1) {
        EC_KEY_free(ec);
        ERR_clear_error();
        return NULL;
    }
    EVP_PKEY *pkey = EVP_PKEY_new();
    if (!pkey) {
        EC_KEY_free(ec);
        ERR_clear_error();
        return NULL;
    }
    if (EVP_PKEY_assign_EC_KEY(pkey, ec) != 1) {
        EC_KEY_free(ec);
        EVP_PKEY_free(pkey);
        ERR_clear_error();
        return NULL;
    }
    ERR_clear_error();
    return pkey;
}

uint64_t xb_rsa_new(void) {
    EVP_PKEY_CTX *ctx = EVP_PKEY_CTX_new_id(EVP_PKEY_RSA, NULL);
    if (!ctx) {
        ERR_clear_error();
        return 0;
    }
    EVP_PKEY *pkey = NULL;
    int ok = 0;
    if (EVP_PKEY_keygen_init(ctx) == 1 &&
        EVP_PKEY_CTX_set_rsa_keygen_bits(ctx, 1024) == 1 &&
        EVP_PKEY_keygen(ctx, &pkey) == 1 && pkey) {
        ok = 1;
    }
    EVP_PKEY_CTX_free(ctx);
    ERR_clear_error();
    if (!ok || !pkey) {
        EVP_PKEY_free(pkey);
        return 0;
    }
    return xb_key_add(pkey, XB_KEY_RSA);
}

uint64_t xb_p384_new(void) {
    EVP_PKEY *pkey = xb_ec_keygen(NID_secp384r1);
    if (!pkey) return 0;
    return xb_key_add(pkey, XB_KEY_P384);
}

uint64_t xb_x25519_new(void) {
    uint8_t pub[X25519_PUBLIC_VALUE_LEN];
    uint8_t priv[X25519_PRIVATE_KEY_LEN];
    X25519_keypair(pub, priv);
    EVP_PKEY *pkey = EVP_PKEY_new_raw_private_key(EVP_PKEY_X25519, NULL, priv, sizeof(priv));
    OPENSSL_cleanse(priv, sizeof(priv));
    OPENSSL_cleanse(pub, sizeof(pub));
    ERR_clear_error();
    if (!pkey) return 0;
    return xb_key_add(pkey, XB_KEY_X25519);
}

uint64_t xb_x25519_from_secret(const uint8_t *secret, size_t len) {
    if (!secret || len != 32u) return 0;
    EVP_PKEY *pkey = EVP_PKEY_new_raw_private_key(EVP_PKEY_X25519, NULL, secret, 32u);
    ERR_clear_error();
    if (!pkey) return 0;
    return xb_key_add(pkey, XB_KEY_X25519);
}

int32_t xb_key_free(uint64_t handle) {
    XbKey *k = (XbKey *)xb_table_take(&xb_key_table, handle);
    if (!k) return 0;
    if (k->pkey) {
        EVP_PKEY_free(k->pkey);
        k->pkey = NULL;
    }
    OPENSSL_cleanse(k, sizeof(*k));
    free(k);
    return 0;
}

int64_t xb_public_der(uint64_t handle, uint8_t *out, size_t cap) {
    XbKey *k = xb_key_of(handle);
    if (!k || !out) return -1;
    unsigned char *der = NULL;
    int len = i2d_PUBKEY(k->pkey, &der);
    ERR_clear_error();
    if (len <= 0 || !der) {
        OPENSSL_free(der);
        return -1;
    }
    if ((size_t)len > cap || (size_t)len > XB_MAX_DER) {
        OPENSSL_free(der);
        return -1;
    }
    memcpy(out, der, (size_t)len);
    OPENSSL_free(der);
    return (int64_t)len;
}

int64_t xb_rsa_decrypt(uint64_t handle, const uint8_t *data, size_t len,
                       uint8_t *out, size_t cap) {
    XbKey *k = xb_key_of(handle);
    if (!k || k->kind != XB_KEY_RSA || !out) return -1;
    if (!data || len == 0 || len > 512u) return -1;
    int key_size = EVP_PKEY_size(k->pkey);
    if (key_size <= 0 || (size_t)key_size > 512u) return -1;
    if (len != (size_t)key_size) return -1;
    EVP_PKEY_CTX *ctx = EVP_PKEY_CTX_new(k->pkey, NULL);
    if (!ctx) {
        ERR_clear_error();
        return -1;
    }
    size_t outl = cap;
    int ok = 0;
    if (EVP_PKEY_decrypt_init(ctx) == 1 &&
        EVP_PKEY_CTX_set_rsa_padding(ctx, RSA_PKCS1_PADDING) == 1 &&
        EVP_PKEY_decrypt(ctx, out, &outl, data, len) == 1) {
        ok = 1;
    }
    EVP_PKEY_CTX_free(ctx);
    ERR_clear_error();
    if (!ok || outl > cap) return -1;
    return (int64_t)outl;
}

int64_t xb_rsa_encrypt(uint64_t handle, const uint8_t *data, size_t len,
                       uint8_t *out, size_t cap) {
    XbKey *k = xb_key_of(handle);
    if (!k || k->kind != XB_KEY_RSA || !out || !data) return -1;
    if (len == 0 || len > 117u || len > XB_MAX_INPUT) return -1;
    int key_size = EVP_PKEY_size(k->pkey);
    if (key_size <= 0 || (size_t)key_size > cap) return -1;
    EVP_PKEY_CTX *ctx = EVP_PKEY_CTX_new(k->pkey, NULL);
    if (!ctx) {
        ERR_clear_error();
        return -1;
    }
    size_t outl = cap;
    int ok = 0;
    if (EVP_PKEY_encrypt_init(ctx) == 1 &&
        EVP_PKEY_CTX_set_rsa_padding(ctx, RSA_PKCS1_PADDING) == 1 &&
        EVP_PKEY_encrypt(ctx, out, &outl, data, len) == 1) {
        ok = 1;
    }
    EVP_PKEY_CTX_free(ctx);
    ERR_clear_error();
    if (!ok || outl > cap) return -1;
    return (int64_t)outl;
}

static int xb_ec_is_p384(const EVP_PKEY *pkey) {
    if (!pkey || EVP_PKEY_base_id(pkey) != EVP_PKEY_EC) return 0;
    if (EVP_PKEY_bits(pkey) != 384) return 0;
    const EC_KEY *ec = EVP_PKEY_get0_EC_KEY(pkey);
    if (!ec) return 0;
    const EC_GROUP *group = EC_KEY_get0_group(ec);
    if (!group) return 0;
    return EC_GROUP_get_curve_name(group) == NID_secp384r1;
}

int64_t xb_derive(uint64_t handle, const uint8_t *peer_der, size_t peer_len,
                  uint8_t *out, size_t cap) {
    XbKey *k = xb_key_of(handle);
    if (!k || !peer_der || peer_len == 0 || peer_len > XB_MAX_DER || !out) return -1;
    const unsigned char *p = peer_der;
    EVP_PKEY *peer = d2i_PUBKEY(NULL, &p, (long)peer_len);
    if (!peer) {
        ERR_clear_error();
        return -1;
    }
    int ok = 0;
    size_t outl = cap;
    int64_t ret = -1;
    if (p != peer_der + peer_len) goto done;
    if (k->kind == XB_KEY_P384) {
        if (!xb_ec_is_p384(peer)) goto done;
    } else if (k->kind == XB_KEY_X25519) {
        if (EVP_PKEY_base_id(peer) != EVP_PKEY_X25519) goto done;
    } else {
        goto done;
    }
    EVP_PKEY_CTX *ctx = EVP_PKEY_CTX_new(k->pkey, NULL);
    if (!ctx) goto done;
    if (EVP_PKEY_derive_init(ctx) == 1 &&
        EVP_PKEY_derive_set_peer(ctx, peer) == 1 &&
        EVP_PKEY_derive(ctx, out, &outl) == 1) {
        ok = 1;
    }
    EVP_PKEY_CTX_free(ctx);
    if (!ok || outl > cap) goto done;
    if (k->kind == XB_KEY_P384 && outl != 48u) goto done;
    if (k->kind == XB_KEY_X25519) {
        if (outl != 32u) goto done;
        uint8_t acc = 0;
        for (size_t i = 0; i < outl; i++) acc |= out[i];
        if (acc == 0) goto done;
    }
    ret = (int64_t)outl;
done:
    EVP_PKEY_free(peer);
    ERR_clear_error();
    return ret;
}

int64_t xb_p384_coords(uint64_t handle, uint8_t *out, size_t cap) {
    XbKey *k = xb_key_of(handle);
    if (!k || k->kind != XB_KEY_P384 || !out || cap < 96u) return -1;
    if (!xb_ec_is_p384(k->pkey)) return -1;
    const EC_KEY *ec = EVP_PKEY_get0_EC_KEY(k->pkey);
    if (!ec) return -1;
    const EC_GROUP *group = EC_KEY_get0_group(ec);
    const EC_POINT *pub = EC_KEY_get0_public_key(ec);
    if (!group || !pub) return -1;
    BIGNUM *x = BN_new();
    BIGNUM *y = BN_new();
    int ok = 0;
    if (x && y &&
        EC_POINT_get_affine_coordinates_GFp(group, pub, x, y, NULL) == 1 &&
        BN_bn2binpad(x, out, 48) == 48 &&
        BN_bn2binpad(y, out + 48, 48) == 48) {
        ok = 1;
    }
    BN_free(x);
    BN_free(y);
    ERR_clear_error();
    return ok ? 96 : -1;
}

/* Convert a DER-encoded ECDSA signature to the fixed 96-byte r||s form. */
static int xb_ecdsa_der_to_raw(const uint8_t *der, size_t der_len, uint8_t *raw) {
    const unsigned char *p = der;
    ECDSA_SIG *sig = d2i_ECDSA_SIG(NULL, &p, (long)der_len);
    if (!sig) return 0;
    int ok = 0;
    if (p == der + der_len) {
        const BIGNUM *r = NULL;
        const BIGNUM *s = NULL;
        ECDSA_SIG_get0(sig, &r, &s);
        if (r && s &&
            BN_bn2binpad(r, raw, 48) == 48 &&
            BN_bn2binpad(s, raw + 48, 48) == 48) {
            ok = 1;
        }
    }
    ECDSA_SIG_free(sig);
    return ok;
}

static int xb_normalize_es384_sig(const uint8_t *sig, size_t sig_len, uint8_t *raw) {
    if (sig_len == 96u) {
        memcpy(raw, sig, 96u);
        return 1;
    }
    if (sig_len == 0 || sig_len > 256u) return 0;
    return xb_ecdsa_der_to_raw(sig, sig_len, raw);
}

int64_t xb_es384_sign(uint64_t handle, const uint8_t *data, size_t len,
                      uint8_t *out, size_t cap) {
    XbKey *k = xb_key_of(handle);
    if (!k || k->kind != XB_KEY_P384 || !out || cap < 96u) return -1;
    if (!xb_ec_is_p384(k->pkey)) return -1;
    if (len > XB_MAX_INPUT) return -1;
    if (len > 0 && !data) return -1;
    EVP_MD_CTX *mctx = EVP_MD_CTX_new();
    if (!mctx) return -1;
    unsigned char *der = NULL;
    int64_t ret = -1;
    if (EVP_DigestSignInit(mctx, NULL, EVP_sha384(), NULL, k->pkey) == 1 &&
        EVP_DigestSignUpdate(mctx, data ? data : xb_empty_bytes, len) == 1) {
        size_t siglen = 0;
        if (EVP_DigestSignFinal(mctx, NULL, &siglen) == 1 && siglen > 0 && siglen <= 256u) {
            der = (unsigned char *)OPENSSL_malloc(siglen);
            if (der && EVP_DigestSignFinal(mctx, der, &siglen) == 1) {
                if (xb_ecdsa_der_to_raw(der, siglen, out)) {
                    ret = 96;
                }
            }
        }
    }
    OPENSSL_free(der);
    EVP_MD_CTX_free(mctx);
    ERR_clear_error();
    return ret;
}

static int xb_ecdsa_verify_raw(EVP_PKEY *pkey, const uint8_t *data, size_t data_len,
                               const uint8_t *raw_sig) {
    if (!pkey || !raw_sig) return 0;
    BIGNUM *r = BN_bin2bn(raw_sig, 48, NULL);
    BIGNUM *s = BN_bin2bn(raw_sig + 48, 48, NULL);
    if (!r || !s) {
        BN_free(r);
        BN_free(s);
        return 0;
    }
    ECDSA_SIG *sig = ECDSA_SIG_new();
    if (!sig || ECDSA_SIG_set0(sig, r, s) != 1) {
        ECDSA_SIG_free(sig);
        BN_free(r);
        BN_free(s);
        return 0;
    }
    unsigned char *der = NULL;
    int der_len = i2d_ECDSA_SIG(sig, &der);
    ECDSA_SIG_free(sig);
    if (der_len <= 0 || !der) {
        OPENSSL_free(der);
        return 0;
    }
    EVP_MD_CTX *mctx = EVP_MD_CTX_new();
    int ok = 0;
    if (mctx &&
        EVP_DigestVerifyInit(mctx, NULL, EVP_sha384(), NULL, pkey) == 1 &&
        EVP_DigestVerifyUpdate(mctx, data ? data : xb_empty_bytes, data_len) == 1 &&
        EVP_DigestVerifyFinal(mctx, der, (size_t)der_len) == 1) {
        ok = 1;
    }
    EVP_MD_CTX_free(mctx);
    OPENSSL_free(der);
    ERR_clear_error();
    return ok;
}

int64_t xb_es384_verify(const uint8_t *der, size_t der_len,
                        const uint8_t *data, size_t data_len,
                        const uint8_t *sig, size_t sig_len) {
    if (!der || der_len == 0 || der_len > XB_MAX_DER || !sig || data_len > XB_MAX_INPUT) return 0;
    if (data_len > 0 && !data) return 0;
    uint8_t raw[96];
    if (!xb_normalize_es384_sig(sig, sig_len, raw)) return 0;
    const unsigned char *p = der;
    EVP_PKEY *pkey = d2i_PUBKEY(NULL, &p, (long)der_len);
    if (!pkey) {
        ERR_clear_error();
        return 0;
    }
    int ok = 0;
    if (p == der + der_len && xb_ec_is_p384(pkey)) {
        ok = xb_ecdsa_verify_raw(pkey, data, data_len, raw);
    }
    EVP_PKEY_free(pkey);
    ERR_clear_error();
    return ok ? 1 : 0;
}

int64_t xb_rs256_verify(const uint8_t *n, size_t n_len,
                        const uint8_t *e, size_t e_len,
                        const uint8_t *data, size_t data_len,
                        const uint8_t *sig, size_t sig_len) {
    if (!n || !e || !sig || n_len < 64u || n_len > 512u || e_len == 0 || e_len > 8u) return 0;
    if (data_len > XB_MAX_INPUT) return 0;
    if (data_len > 0 && !data) return 0;
    if (sig_len != n_len) return 0;

    BIGNUM *bn_n = BN_bin2bn(n, (int)n_len, NULL);
    BIGNUM *bn_e = BN_bin2bn(e, (int)e_len, NULL);
    if (!bn_n || !bn_e) {
        BN_free(bn_n);
        BN_free(bn_e);
        ERR_clear_error();
        return 0;
    }
    int ok = 0;
    RSA *rsa = NULL;
    EVP_PKEY *pkey = NULL;
    EVP_MD_CTX *mctx = NULL;
    if (BN_is_zero(bn_n) || BN_is_negative(bn_n) || !BN_is_odd(bn_n)) goto done;
    if (BN_is_zero(bn_e) || BN_is_negative(bn_e)) goto done;
    if (BN_num_bits(bn_n) < 512 || BN_num_bits(bn_n) > 4096) goto done;

    rsa = RSA_new();
    if (!rsa) goto done;
    if (RSA_set0_key(rsa, bn_n, bn_e, NULL) != 1) goto done;
    bn_n = NULL;
    bn_e = NULL;

    pkey = EVP_PKEY_new();
    if (!pkey) goto done;
    if (EVP_PKEY_assign_RSA(pkey, rsa) != 1) goto done;
    rsa = NULL;
    if (EVP_PKEY_size(pkey) != (int)n_len) goto done;

    mctx = EVP_MD_CTX_new();
    if (!mctx) goto done;
    if (EVP_DigestVerifyInit(mctx, NULL, EVP_sha256(), NULL, pkey) == 1 &&
        EVP_DigestVerifyUpdate(mctx, data ? data : xb_empty_bytes, data_len) == 1 &&
        EVP_DigestVerifyFinal(mctx, sig, sig_len) == 1) {
        ok = 1;
    }
done:
    EVP_MD_CTX_free(mctx);
    EVP_PKEY_free(pkey);
    RSA_free(rsa);
    BN_free(bn_n);
    BN_free(bn_e);
    ERR_clear_error();
    return ok ? 1 : 0;
}

/* ------------------------------------------------------------------------- */
/* Stateful AES-CFB8 (16-byte key) / AES-CTR (32-byte key)                    */
/* ------------------------------------------------------------------------- */

typedef struct XbCipher {
    EVP_CIPHER_CTX *ctx;
} XbCipher;

uint64_t xb_cipher_new(const uint8_t *key, size_t key_len,
                       const uint8_t *iv, size_t iv_len,
                       int32_t encrypt) {
    if (!key || !iv || iv_len != 16u) return 0;
    const EVP_CIPHER *cipher = NULL;
    if (key_len == 16u) {
        cipher = EVP_aes_128_cfb8();
    } else if (key_len == 32u) {
        cipher = EVP_aes_256_ctr();
    } else {
        return 0;
    }
    if (!cipher) return 0;
    EVP_CIPHER_CTX *ctx = EVP_CIPHER_CTX_new();
    if (!ctx) return 0;
    if (EVP_CipherInit_ex(ctx, cipher, NULL, key, iv, encrypt ? 1 : 0) != 1) {
        EVP_CIPHER_CTX_free(ctx);
        return 0;
    }
    if (EVP_CIPHER_CTX_set_padding(ctx, 0) != 1) {
        EVP_CIPHER_CTX_free(ctx);
        return 0;
    }
    XbCipher *c = (XbCipher *)calloc(1, sizeof(*c));
    if (!c) {
        EVP_CIPHER_CTX_free(ctx);
        return 0;
    }
    c->ctx = ctx;
    uint64_t h = xb_table_add(&xb_cipher_table, c);
    if (h == 0) {
        EVP_CIPHER_CTX_free(ctx);
        OPENSSL_cleanse(c, sizeof(*c));
        free(c);
        return 0;
    }
    return h;
}

int64_t xb_crypt(uint64_t handle, const uint8_t *data, size_t len,
                 uint8_t *out, size_t cap) {
    if (!out) return -1;
    XbCipher *c = (XbCipher *)xb_table_get(&xb_cipher_table, handle);
    if (!c || !c->ctx) return -1;
    if (len > XB_MAX_CRYPT || len > (size_t)0x7fffffffu || len > cap) return -1;
    if (len > 0 && !data) return -1;
    if (len == 0) return 0;
    int outl = 0;
    if (EVP_CipherUpdate(c->ctx, out, &outl, data, (int)len) != 1) return -1;
    if (outl < 0 || (size_t)outl > cap) return -1;
    return (int64_t)outl;
}

int32_t xb_cipher_free(uint64_t handle) {
    XbCipher *c = (XbCipher *)xb_table_take(&xb_cipher_table, handle);
    if (!c) return 0;
    if (c->ctx) {
        EVP_CIPHER_CTX_free(c->ctx);
        c->ctx = NULL;
    }
    OPENSSL_cleanse(c, sizeof(*c));
    free(c);
    return 0;
}

/* ------------------------------------------------------------------------- */
/* Bounded HTTPS client (TLS 1.2/1.3, verified chain, SNI, hostname)          */
/* ------------------------------------------------------------------------- */

static int xb_poll_fd(xb_sock_t fd, short events, uint64_t deadline_ms) {
    for (;;) {
        uint64_t now = xb_now_ms();
        if (now >= deadline_ms) return 0;
        uint64_t rem = deadline_ms - now;
        int timeout = rem > 1000u ? 1000 : (int)rem;
#ifdef _WIN32
        WSAPOLLFD pfd;
        pfd.fd = fd;
        pfd.events = events;
        pfd.revents = 0;
        int r = WSAPoll(&pfd, 1u, timeout);
        if (r > 0) {
            if (pfd.revents & (POLLERR | POLLNVAL)) return -1;
            if (pfd.revents & (events | POLLHUP)) return 1;
            return 1;
        }
        if (r == 0) continue;
        if (WSAGetLastError() == WSAEINTR) continue;
        return -1;
#else
        struct pollfd pfd;
        pfd.fd = fd;
        pfd.events = events;
        pfd.revents = 0;
        int r = poll(&pfd, 1, timeout);
        if (r > 0) {
            if (pfd.revents & (POLLERR | POLLNVAL)) return -1;
            if (pfd.revents & (events | POLLHUP)) return 1;
            return 1;
        }
        if (r == 0) continue;
        if (errno == EINTR) continue;
        return -1;
#endif
    }
}

static int xb_set_nonblocking(xb_sock_t fd) {
#ifdef _WIN32
    u_long mode = 1;
    return ioctlsocket(fd, FIONBIO, &mode) == 0 ? 0 : -1;
#else
    int flags = fcntl(fd, F_GETFL, 0);
    if (flags < 0) return -1;
    return fcntl(fd, F_SETFL, flags | O_NONBLOCK);
#endif
}

static xb_sock_t xb_tcp_connect(const char *host, uint16_t port, uint64_t deadline_ms) {
    if (!xb_wsa_ensure()) return XB_INVALID_SOCK;
    char portbuf[16];
    int pn = snprintf(portbuf, sizeof(portbuf), "%u", (unsigned)port);
    if (pn <= 0 || (size_t)pn >= sizeof(portbuf)) return XB_INVALID_SOCK;
    struct addrinfo hints;
    memset(&hints, 0, sizeof(hints));
    hints.ai_family = AF_UNSPEC;
    hints.ai_socktype = SOCK_STREAM;
    hints.ai_protocol = IPPROTO_TCP;
    struct addrinfo *res = NULL;
    if (getaddrinfo(host, portbuf, &hints, &res) != 0 || !res) return XB_INVALID_SOCK;
    xb_sock_t fd = XB_INVALID_SOCK;
    for (struct addrinfo *ai = res; ai; ai = ai->ai_next) {
        xb_sock_t s = socket(ai->ai_family, ai->ai_socktype, ai->ai_protocol);
        if (!xb_sock_valid(s)) continue;
#ifdef _WIN32
        (void)SetHandleInformation((HANDLE)s, HANDLE_FLAG_INHERIT, 0);
#endif
        if (xb_set_nonblocking(s) != 0) {
            xb_sock_close(s);
            continue;
        }
        int r = connect(s, ai->ai_addr, (int)ai->ai_addrlen);
        if (r == 0) {
            fd = s;
            break;
        }
#ifdef _WIN32
        int werr = WSAGetLastError();
        if (werr == WSAEWOULDBLOCK || werr == WSAEINPROGRESS) {
#else
        if (errno == EINPROGRESS) {
#endif
            uint64_t connect_deadline = xb_now_ms() + XB_TCP_CONNECT_TIMEOUT_MS;
            if (connect_deadline > deadline_ms) connect_deadline = deadline_ms;
            int w = xb_poll_fd(s, POLLOUT, connect_deadline);
            if (w > 0) {
                int soerr = 0;
                socklen_t slen = (socklen_t)sizeof(soerr);
#ifdef _WIN32
                if (getsockopt(s, SOL_SOCKET, SO_ERROR, (char *)&soerr, &slen) == 0 && soerr == 0) {
#else
                if (getsockopt(s, SOL_SOCKET, SO_ERROR, &soerr, &slen) == 0 && soerr == 0) {
#endif
                    fd = s;
                    break;
                }
            }
        }
        xb_sock_close(s);
    }
    freeaddrinfo(res);
    return fd;
}

static int xb_ssl_connect_wait(SSL *ssl, xb_sock_t fd, uint64_t deadline_ms) {
    for (;;) {
        int r = SSL_connect(ssl);
        if (r == 1) return 0;
        int e = SSL_get_error(ssl, r);
        short ev;
        if (e == SSL_ERROR_WANT_READ) ev = POLLIN;
        else if (e == SSL_ERROR_WANT_WRITE) ev = POLLOUT;
        else return -1;
        if (xb_poll_fd(fd, ev, deadline_ms) <= 0) return -1;
    }
}

static int xb_ssl_write_all(SSL *ssl, xb_sock_t fd, uint64_t deadline_ms,
                            const uint8_t *buf, size_t len) {
    size_t off = 0;
    while (off < len) {
        size_t chunk = len - off;
        if (chunk > 16384u) chunk = 16384u;
        int r = SSL_write(ssl, buf + off, (int)chunk);
        if (r > 0) {
            off += (size_t)r;
            continue;
        }
        int e = SSL_get_error(ssl, r);
        short ev;
        if (e == SSL_ERROR_WANT_READ) ev = POLLIN;
        else if (e == SSL_ERROR_WANT_WRITE) ev = POLLOUT;
        else return -1;
        if (xb_poll_fd(fd, ev, deadline_ms) <= 0) return -1;
    }
    return 0;
}

typedef struct XbReader {
    SSL *ssl;
    xb_sock_t fd;
    uint64_t deadline_ms;
    const uint8_t *init;
    size_t init_len;
    size_t init_pos;
    uint8_t buf[4096];
    size_t pos;
    size_t len;
} XbReader;

/* Returns 1 with bytes, 0 on clean EOF, -1 on error/timeout. */
static int xb_reader_fill(XbReader *r) {
    for (;;) {
        int n = SSL_read(r->ssl, r->buf, (int)sizeof(r->buf));
        if (n > 0) {
            r->pos = 0;
            r->len = (size_t)n;
            return 1;
        }
        int e = SSL_get_error(r->ssl, n);
        short ev;
        if (e == SSL_ERROR_WANT_READ) ev = POLLIN;
        else if (e == SSL_ERROR_WANT_WRITE) ev = POLLOUT;
        else if (e == SSL_ERROR_ZERO_RETURN) return 0;
        else return -1;
        if (xb_poll_fd(r->fd, ev, r->deadline_ms) <= 0) return -1;
    }
}

/* 1 = ok, 0 = EOF before n bytes, -1 = error. */
static int xb_reader_read(XbReader *r, uint8_t *dst, size_t n) {
    size_t done = 0;
    while (done < n) {
        if (r->init_pos < r->init_len) {
            size_t take = r->init_len - r->init_pos;
            if (take > n - done) take = n - done;
            memcpy(dst + done, r->init + r->init_pos, take);
            r->init_pos += take;
            done += take;
            continue;
        }
        if (r->pos < r->len) {
            size_t take = r->len - r->pos;
            if (take > n - done) take = n - done;
            memcpy(dst + done, r->buf + r->pos, take);
            r->pos += take;
            done += take;
            continue;
        }
        int f = xb_reader_fill(r);
        if (f <= 0) return f;
    }
    return 1;
}

/* Reads one CRLF-terminated line (without CRLF) into dst, bounded by cap-1.
 * Returns length (>=0), -1 on error/too long. */
static int64_t xb_reader_line(XbReader *r, char *dst, size_t cap) {
    size_t n = 0;
    for (;;) {
        uint8_t c = 0;
        int got = xb_reader_read(r, &c, 1);
        if (got != 1) return -1;
        if (c == '\r') {
            uint8_t lf = 0;
            if (xb_reader_read(r, &lf, 1) != 1 || lf != '\n') return -1;
            dst[n] = '\0';
            return (int64_t)n;
        }
        if (c == '\n') {
            dst[n] = '\0';
            return (int64_t)n;
        }
        if (c < 0x20u || c > 0x7eu || n + 1u >= cap) return -1;
        dst[n++] = (char)c;
    }
}

static int xb_validate_host(const uint8_t *host, size_t host_len, char *out) {
    if (!host || host_len == 0 || host_len > XB_MAX_HOST) return 0;
    for (size_t i = 0; i < host_len; i++) {
        uint8_t c = host[i];
        int ok = (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') ||
                 (c >= '0' && c <= '9') || c == '.' || c == '-' || c == '_';
        if (!ok) return 0;
    }
    if (host[0] == '.' || host[host_len - 1] == '.') return 0;
    memcpy(out, host, host_len);
    out[host_len] = '\0';
    return 1;
}

static int xb_validate_path(const uint8_t *path, size_t path_len, char *out) {
    if (!path || path_len == 0 || path_len > XB_MAX_PATH) return 0;
    if (path[0] != '/') return 0;
    for (size_t i = 0; i < path_len; i++) {
        uint8_t c = path[i];
        if (c < 0x21u || c > 0x7eu) return 0;
    }
    memcpy(out, path, path_len);
    out[path_len] = '\0';
    return 1;
}

static int xb_header_contains_token(const char *value, const char *token) {
    size_t tlen = strlen(token);
    size_t vlen = strlen(value);
    if (tlen == 0 || vlen < tlen) return 0;
    for (size_t i = 0; i + tlen <= vlen; i++) {
        if (strncasecmp(value + i, token, tlen) == 0) return 1;
    }
    return 0;
}

static int xb_parse_decimal_u64(const char *s, uint64_t *out) {
    if (!s || !*s) return 0;
    uint64_t v = 0;
    for (const char *p = s; *p; p++) {
        if (*p < '0' || *p > '9') return 0;
        uint64_t d = (uint64_t)(*p - '0');
        if (v > (UINT64_MAX - d) / 10u) return 0;
        v = v * 10u + d;
    }
    *out = v;
    return 1;
}

static int xb_parse_hex_u64(const char *s, size_t len, uint64_t *out) {
    if (!s || len == 0 || len > 16u) return 0;
    uint64_t v = 0;
    for (size_t i = 0; i < len; i++) {
        char c = s[i];
        uint64_t d;
        if (c >= '0' && c <= '9') d = (uint64_t)(c - '0');
        else if (c >= 'a' && c <= 'f') d = (uint64_t)(c - 'a' + 10);
        else if (c >= 'A' && c <= 'F') d = (uint64_t)(c - 'A' + 10);
        else return 0;
        if (v > (UINT64_MAX - d) / 16u) return 0;
        v = v * 16u + d;
    }
    *out = v;
    return 1;
}

static int xb_http_read_chunked(XbReader *r, uint8_t *out, size_t limit, size_t cap,
                                size_t *out_len) {
    size_t total = 0;
    for (;;) {
        char line[256];
        int64_t ll = xb_reader_line(r, line, sizeof(line));
        if (ll < 0) return -1;
        const char *p = line;
        const char *end = line + (size_t)ll;
        while (p < end && (*p == ' ' || *p == '\t')) p++;
        const char *semi = memchr(p, ';', (size_t)(end - p));
        const char *hex_end = semi ? semi : end;
        while (hex_end > p && (hex_end[-1] == ' ' || hex_end[-1] == '\t')) hex_end--;
        uint64_t chunk = 0;
        if (!xb_parse_hex_u64(p, (size_t)(hex_end - p), &chunk)) return -1;
        if (chunk == 0) {
            size_t trailer_total = 0;
            for (;;) {
                char tline[256];
                int64_t tl = xb_reader_line(r, tline, sizeof(tline));
                if (tl < 0) return -1;
                if (tl == 0) break;
                trailer_total += (size_t)tl;
                if (trailer_total > 8192u) return -1;
            }
            *out_len = total;
            return 0;
        }
        if (chunk > limit - total || chunk > cap - total) return -1;
        int rr = xb_reader_read(r, out + total, (size_t)chunk);
        if (rr != 1) return -1;
        total += (size_t)chunk;
        uint8_t crlf[2];
        if (xb_reader_read(r, crlf, 2) != 1 || crlf[0] != '\r' || crlf[1] != '\n') return -1;
    }
}

/* Shared HTTPS GET implementation.  port == 443 and ca_pem == NULL uses the
 * system trust store.  Returns body length (>= 0) or -1 on any failure. */
static int64_t xb_https_get_impl(const uint8_t *host, size_t host_len,
                                 uint16_t port,
                                 const uint8_t *path, size_t path_len,
                                 uint64_t limit,
                                 const uint8_t *ca_pem, size_t ca_len,
                                 uint8_t *out, size_t cap) {
    char host_s[XB_MAX_HOST + 1];
    char path_s[XB_MAX_PATH + 1];
    if (!xb_validate_host(host, host_len, host_s)) return -1;
    if (!xb_validate_path(path, path_len, path_s)) return -1;
    if (port == 0) return -1;
    if (limit == 0 || limit > XB_MAX_HTTPS_LIMIT || limit > cap) return -1;
    if (!out) return -1;
    if (ca_len > XB_MAX_HTTPS_LIMIT || (ca_len > 0 && !ca_pem)) return -1;

    if (!xb_wsa_ensure()) return -1;
    uint64_t deadline = xb_now_ms() + XB_HTTPS_DEADLINE_MS;
    SSL_CTX *ctx = SSL_CTX_new(TLS_client_method());
    if (!ctx) return -1;
    SSL *ssl = NULL;
    xb_sock_t fd = XB_INVALID_SOCK;
    int64_t ret = -1;
    uint8_t *hdr = NULL;
    char *req = NULL;

    if (SSL_CTX_set_min_proto_version(ctx, TLS1_2_VERSION) != 1) goto done;
    SSL_CTX_set_verify(ctx, SSL_VERIFY_PEER, NULL);
    if (ca_pem && ca_len > 0) {
        BIO *cbio = BIO_new_mem_buf(ca_pem, (int)ca_len);
        if (!cbio) goto done;
        X509_STORE *store = SSL_CTX_get_cert_store(ctx);
        int added = 0;
        X509 *cert = NULL;
        while ((cert = PEM_read_bio_X509(cbio, NULL, NULL, NULL)) != NULL) {
            if (X509_STORE_add_cert(store, cert) == 1) added++;
            X509_free(cert);
            cert = NULL;
        }
        ERR_clear_error();
        BIO_free(cbio);
        if (added == 0) goto done;
    } else {
#ifdef _WIN32
        HCERTSTORE hstore = CertOpenSystemStoreW(0, L"ROOT");
        if (!hstore) goto done;
        X509_STORE *store = SSL_CTX_get_cert_store(ctx);
        if (!store) {
            (void)CertCloseStore(hstore, 0);
            goto done;
        }
        int added = 0;
        PCCERT_CONTEXT pctx = NULL;
        while ((pctx = CertEnumCertificatesInStore(hstore, pctx)) != NULL) {
            if (!pctx->pbCertEncoded || pctx->cbCertEncoded == 0) continue;
            const unsigned char *der = (const unsigned char *)pctx->pbCertEncoded;
            X509 *cert = d2i_X509(NULL, &der, (long)pctx->cbCertEncoded);
            if (!cert) {
                ERR_clear_error();
                continue;
            }
            if (X509_STORE_add_cert(store, cert) == 1) {
                added++;
            } else {
                ERR_clear_error();
            }
            X509_free(cert);
        }
        (void)CertCloseStore(hstore, 0);
        if (added == 0) goto done;
#else
        if (SSL_CTX_set_default_verify_paths(ctx) != 1) goto done;
#endif
    }

    fd = xb_tcp_connect(host_s, port, deadline);
    if (!xb_sock_valid(fd)) goto done;
#ifdef _WIN32
    if ((uint64_t)fd > (uint64_t)INT_MAX) goto done;
#endif
    ssl = SSL_new(ctx);
    if (!ssl) goto done;
    if (SSL_set_fd(ssl, (int)fd) != 1) goto done;
    struct in_addr in4;
    struct in6_addr in6;
    int is_ip = inet_pton(AF_INET, host_s, &in4) == 1 || inet_pton(AF_INET6, host_s, &in6) == 1;
    if (!is_ip) {
        if (SSL_set_tlsext_host_name(ssl, host_s) != 1) goto done;
        if (SSL_set1_host(ssl, host_s) != 1) goto done;
    } else {
        if (X509_VERIFY_PARAM_set1_ip_asc(SSL_get0_param(ssl), host_s) != 1) goto done;
    }
    if (xb_ssl_connect_wait(ssl, fd, deadline) != 0) goto done;
    if (SSL_get_verify_result(ssl) != X509_V_OK) goto done;

    size_t req_cap = path_len + host_len + 160u;
    req = (char *)malloc(req_cap);
    if (!req) goto done;
    int rn = snprintf(req, req_cap,
                      "GET %s HTTP/1.1\r\n"
                      "Host: %s\r\n"
                      "User-Agent: xbeichen-proxy\r\n"
                      "Accept: */*\r\n"
                      "Accept-Encoding: identity\r\n"
                      "Connection: close\r\n\r\n",
                      path_s, host_s);
    if (rn <= 0 || (size_t)rn >= req_cap) goto done;
    if (xb_ssl_write_all(ssl, fd, deadline, (const uint8_t *)req, (size_t)rn) != 0) goto done;

    hdr = (uint8_t *)malloc(XB_MAX_HTTP_HEADER + 4u);
    if (!hdr) goto done;
    size_t hdr_len = 0;
    size_t header_end = 0;
    int have_header_end = 0;
    while (!have_header_end) {
        if (hdr_len >= XB_MAX_HTTP_HEADER) goto done;
        size_t want = XB_MAX_HTTP_HEADER - hdr_len;
        if (want > 4096u) want = 4096u;
        int n = SSL_read(ssl, hdr + hdr_len, (int)want);
        if (n > 0) {
            hdr_len += (size_t)n;
            for (size_t i = 0; i + 3u < hdr_len; i++) {
                if (hdr[i] == '\r' && hdr[i + 1] == '\n' &&
                    hdr[i + 2] == '\r' && hdr[i + 3] == '\n') {
                    header_end = i + 4u;
                    have_header_end = 1;
                    break;
                }
            }
            continue;
        }
        int e = SSL_get_error(ssl, n);
        short ev;
        if (e == SSL_ERROR_WANT_READ) ev = POLLIN;
        else if (e == SSL_ERROR_WANT_WRITE) ev = POLLOUT;
        else goto done;
        if (xb_poll_fd(fd, ev, deadline) <= 0) goto done;
    }
    if (header_end < 12u) goto done;

    /* Parse status line: HTTP/1.x 200 ... */
    size_t line_end = 0;
    int found_crlf = 0;
    for (size_t i = 0; i + 1u < header_end; i++) {
        if (hdr[i] == '\r' && hdr[i + 1] == '\n') {
            line_end = i;
            found_crlf = 1;
            break;
        }
    }
    if (!found_crlf || line_end < 12u) goto done;
    if (memcmp(hdr, "HTTP/1.", 7) != 0) goto done;
    if (hdr[7] != '0' && hdr[7] != '1') goto done;
    if (hdr[8] != ' ') goto done;
    if (line_end > 12u && hdr[12] != ' ') goto done;
    /* Distinguish an authoritative missing profile from a transport or API
     * failure. Generic HTTPS callers still treat all negative results as errors. */
    if (!memcmp(hdr + 9, "404", 3) || !memcmp(hdr + 9, "204", 3)) {
        ret = -404;
        goto done;
    }
    if (memcmp(hdr + 9, "200", 3)) goto done;

    int chunked = 0;
    int have_cl = 0;
    uint64_t content_len = 0;
    size_t pos = line_end + 2u;
    size_t header_count = 0;
    while (pos < header_end) {
        size_t eol = pos;
        while (eol + 1u < header_end && !(hdr[eol] == '\r' && hdr[eol + 1u] == '\n')) eol++;
        if (eol + 1u >= header_end) goto done;
        size_t llen = eol - pos;
        if (llen == 0) {
            pos = eol + 2u;
            break;
        }
        if (++header_count > 100u) goto done;
        const uint8_t *line = hdr + pos;
        size_t colon = llen;
        for (size_t i = 0; i < llen; i++) {
            if (line[i] == ':') {
                colon = i;
                break;
            }
        }
        if (colon == llen || colon == 0) goto done;
        size_t vs = colon + 1u;
        while (vs < llen && (line[vs] == ' ' || line[vs] == '\t')) vs++;
        size_t ve = llen;
        while (ve > vs && (line[ve - 1u] == ' ' || line[ve - 1u] == '\t')) ve--;
        char name[64];
        char value[512];
        if (colon >= sizeof(name) || (ve - vs) >= sizeof(value)) goto done;
        memcpy(name, line, colon);
        name[colon] = '\0';
        memcpy(value, line + vs, ve - vs);
        value[ve - vs] = '\0';
        if (strcasecmp(name, "content-length") == 0) {
            uint64_t v = 0;
            if (!xb_parse_decimal_u64(value, &v)) goto done;
            if (have_cl && v != content_len) goto done;
            have_cl = 1;
            content_len = v;
        } else if (strcasecmp(name, "transfer-encoding") == 0) {
            if (xb_header_contains_token(value, "chunked")) {
                chunked = 1;
            } else {
                goto done;
            }
        }
        pos = eol + 2u;
    }

    XbReader reader;
    memset(&reader, 0, sizeof(reader));
    reader.ssl = ssl;
    reader.fd = fd;
    reader.deadline_ms = deadline;
    reader.init = hdr + header_end;
    reader.init_len = hdr_len - header_end;

    if (chunked) {
        size_t out_len = 0;
        if (xb_http_read_chunked(&reader, out, (size_t)limit, cap, &out_len) != 0) goto done;
        ret = (int64_t)out_len;
    } else if (have_cl) {
        if (content_len > limit || content_len > cap) goto done;
        if (content_len > 0) {
            if (xb_reader_read(&reader, out, (size_t)content_len) != 1) goto done;
        }
        ret = (int64_t)content_len;
    } else {
        size_t total = 0;
        for (;;) {
            if (total == (size_t)limit) {
                uint8_t extra = 0;
                int got = xb_reader_read(&reader, &extra, 1);
                if (got == 1) goto done;
                if (got < 0) goto done;
                break;
            }
            uint8_t one = 0;
            int got = xb_reader_read(&reader, &one, 1);
            if (got == 0) break;
            if (got < 0) goto done;
            out[total++] = one;
        }
        ret = (int64_t)total;
    }

done:
    if (ssl) SSL_free(ssl);
    if (ctx) SSL_CTX_free(ctx);
    if (xb_sock_valid(fd)) xb_sock_close(fd);
    if (hdr) free(hdr);
    if (req) free(req);
    ERR_clear_error();
    return ret;
}

#include "xb_login_db.inc"
#include "xb_login_password.inc"

int64_t xb_https_get(const uint8_t *host, size_t host_len,
                     const uint8_t *path, size_t path_len,
                     uint64_t limit, uint8_t *out, size_t cap) {
    return xb_https_get_impl(host, host_len, 443, path, path_len, limit, NULL, 0, out, cap);
}

int64_t xb_https_get_ex(const uint8_t *host, size_t host_len,
                        uint64_t port,
                        const uint8_t *path, size_t path_len,
                        uint64_t limit,
                        const uint8_t *ca_pem, size_t ca_len,
                        uint8_t *out, size_t cap) {
    if (port == 0 || port > 65535u) return -1;
    return xb_https_get_impl(host, host_len, (uint16_t)port, path, path_len,
                             limit, ca_pem, ca_len, out, cap);
}

/* ------------------------------------------------------------------------- */
/* TLS server (SSL_CTX / SSL / memory BIO)                                    */
/* ------------------------------------------------------------------------- */

typedef struct XbTlsServer {
    SSL_CTX *ctx;
} XbTlsServer;

typedef struct XbTlsConn {
    SSL *ssl;
    int started;
} XbTlsConn;

static int xb_alpn_select_cb(SSL *ssl, const unsigned char **out, unsigned char *outlen,
                             const unsigned char *in, unsigned int inlen, void *arg) {
    (void)ssl;
    (void)arg;
    static const unsigned char proto[] = "http/1.1";
    if (SSL_select_next_proto((unsigned char **)out, outlen, in, inlen,
                              proto, (unsigned int)(sizeof(proto) - 1)) ==
        OPENSSL_NPN_NEGOTIATED) {
        return SSL_TLSEXT_ERR_OK;
    }
    return SSL_TLSEXT_ERR_NOACK;
}

uint64_t xb_tls_server_new(const uint8_t *cert_pem, size_t cert_len,
                           const uint8_t *key_pem, size_t key_len) {
    if (!cert_pem || !key_pem || cert_len == 0 || key_len == 0 ||
        cert_len > 65536u || key_len > 65536u) {
        return 0;
    }
    SSL_CTX *ctx = SSL_CTX_new(TLS_server_method());
    if (!ctx) return 0;
    BIO *cbio = NULL;
    BIO *kbio = NULL;
    X509 *cert = NULL;
    EVP_PKEY *key = NULL;
    int ok = 0;
    if (SSL_CTX_set_min_proto_version(ctx, TLS1_2_VERSION) != 1) goto done;
    cbio = BIO_new_mem_buf(cert_pem, (int)cert_len);
    if (!cbio) goto done;
    int certs = 0;
    while ((cert = PEM_read_bio_X509(cbio, NULL, NULL, NULL)) != NULL) {
        if (certs == 0) {
            if (SSL_CTX_use_certificate(ctx, cert) != 1) goto done;
        } else {
            if (SSL_CTX_add_extra_chain_cert(ctx, cert) != 1) goto done;
            cert = NULL; /* ownership transferred */
        }
        certs++;
        if (cert) {
            X509_free(cert);
            cert = NULL;
        }
    }
    ERR_clear_error();
    if (certs == 0) goto done;
    kbio = BIO_new_mem_buf(key_pem, (int)key_len);
    if (!kbio) goto done;
    key = PEM_read_bio_PrivateKey(kbio, NULL, NULL, NULL);
    if (!key) goto done;
    if (SSL_CTX_use_PrivateKey(ctx, key) != 1) goto done;
    if (SSL_CTX_check_private_key(ctx) != 1) goto done;
    SSL_CTX_set_alpn_select_cb(ctx, xb_alpn_select_cb, NULL);
    ok = 1;
done:
    if (cert) X509_free(cert);
    if (key) EVP_PKEY_free(key);
    if (cbio) BIO_free(cbio);
    if (kbio) BIO_free(kbio);
    if (!ok) {
        SSL_CTX_free(ctx);
        ERR_clear_error();
        return 0;
    }
    ERR_clear_error();
    XbTlsServer *srv = (XbTlsServer *)calloc(1, sizeof(*srv));
    if (!srv) {
        SSL_CTX_free(ctx);
        return 0;
    }
    srv->ctx = ctx;
    uint64_t h = xb_table_add(&xb_tls_server_table, srv);
    if (h == 0) {
        SSL_CTX_free(ctx);
        OPENSSL_cleanse(srv, sizeof(*srv));
        free(srv);
        return 0;
    }
    return h;
}

static XbTlsServer *xb_tls_server_of(uint64_t handle) {
    XbTlsServer *srv = (XbTlsServer *)xb_table_get(&xb_tls_server_table, handle);
    if (!srv || !srv->ctx) return NULL;
    return srv;
}

int32_t xb_tls_server_free(uint64_t handle) {
    XbTlsServer *srv = (XbTlsServer *)xb_table_take(&xb_tls_server_table, handle);
    if (!srv) return 0;
    if (srv->ctx) {
        SSL_CTX_free(srv->ctx);
        srv->ctx = NULL;
    }
    OPENSSL_cleanse(srv, sizeof(*srv));
    free(srv);
    return 0;
}

uint64_t xb_tls_conn_new(uint64_t server_handle) {
    XbTlsServer *srv = xb_tls_server_of(server_handle);
    if (!srv) return 0;
    SSL *ssl = SSL_new(srv->ctx);
    if (!ssl) return 0;
    BIO *rbio = BIO_new(BIO_s_mem());
    BIO *wbio = BIO_new(BIO_s_mem());
    if (!rbio || !wbio) {
        BIO_free(rbio);
        BIO_free(wbio);
        SSL_free(ssl);
        return 0;
    }
    BIO_set_mem_eof_return(rbio, -1);
    BIO_set_mem_eof_return(wbio, -1);
    SSL_set_bio(ssl, rbio, wbio);
    SSL_set_accept_state(ssl);
    XbTlsConn *c = (XbTlsConn *)calloc(1, sizeof(*c));
    if (!c) {
        SSL_free(ssl);
        return 0;
    }
    c->ssl = ssl;
    uint64_t h = xb_table_add(&xb_tls_conn_table, c);
    if (h == 0) {
        SSL_free(ssl);
        OPENSSL_cleanse(c, sizeof(*c));
        free(c);
        return 0;
    }
    return h;
}

static XbTlsConn *xb_tls_conn_of(uint64_t handle) {
    XbTlsConn *c = (XbTlsConn *)xb_table_get(&xb_tls_conn_table, handle);
    if (!c || !c->ssl) return NULL;
    return c;
}

int64_t xb_tls_conn_feed(uint64_t handle, const uint8_t *data, size_t len) {
    XbTlsConn *c = xb_tls_conn_of(handle);
    if (!c || !data || len == 0 || len > 16384u) return -1;
    BIO *rbio = SSL_get_rbio(c->ssl);
    if (!rbio) return -1;
    size_t pending = BIO_ctrl_pending(rbio);
    if (pending > XB_MAX_TLS_BUF || pending + len > XB_MAX_TLS_BUF) return -1;
    if (BIO_write(rbio, data, (int)len) != (int)len) return -1;
    if (!SSL_is_init_finished(c->ssl)) {
        int r = SSL_do_handshake(c->ssl);
        if (r != 1) {
            int e = SSL_get_error(c->ssl, r);
            if (e != SSL_ERROR_WANT_READ && e != SSL_ERROR_WANT_WRITE) return -1;
        }
    }
    return 0;
}

int64_t xb_tls_conn_done(uint64_t handle) {
    XbTlsConn *c = xb_tls_conn_of(handle);
    if (!c) return 0;
    return SSL_is_init_finished(c->ssl) ? 1 : 0;
}

int64_t xb_tls_conn_pull(uint64_t handle, uint8_t *out, size_t cap) {
    XbTlsConn *c = xb_tls_conn_of(handle);
    if (!c || !out || cap == 0) return -1;
    BIO *wbio = SSL_get_wbio(c->ssl);
    if (!wbio) return -1;
    size_t pending = BIO_ctrl_pending(wbio);
    if (pending == 0) return 0;
    size_t want = pending;
    if (want > cap) want = cap;
    if (want > XB_MAX_TLS_BUF) want = XB_MAX_TLS_BUF;
    int n = BIO_read(wbio, out, (int)want);
    if (n <= 0) return -1;
    return (int64_t)n;
}

int64_t xb_tls_conn_read(uint64_t handle, uint8_t *out, size_t cap) {
    XbTlsConn *c = xb_tls_conn_of(handle);
    if (!c || !out || cap == 0) return -1;
    if (!SSL_is_init_finished(c->ssl)) return 0;
    size_t want = cap;
    if (want > XB_MAX_APP_DATA) want = XB_MAX_APP_DATA;
    int n = SSL_read(c->ssl, out, (int)want);
    if (n > 0) return (int64_t)n;
    int e = SSL_get_error(c->ssl, n);
    if (e == SSL_ERROR_WANT_READ || e == SSL_ERROR_WANT_WRITE) return 0;
    return -1;
}

int64_t xb_tls_conn_write(uint64_t handle, const uint8_t *data, size_t len) {
    XbTlsConn *c = xb_tls_conn_of(handle);
    if (!c || !data || len == 0 || len > XB_MAX_APP_DATA) return -1;
    if (!SSL_is_init_finished(c->ssl)) return -1;
    int r = SSL_write(c->ssl, data, (int)len);
    if (r > 0) return (int64_t)r;
    int e = SSL_get_error(c->ssl, r);
    if (e == SSL_ERROR_WANT_READ || e == SSL_ERROR_WANT_WRITE) return 0;
    return -1;
}

int32_t xb_tls_conn_free(uint64_t handle) {
    XbTlsConn *c = (XbTlsConn *)xb_table_take(&xb_tls_conn_table, handle);
    if (!c) return 0;
    if (c->ssl) {
        SSL_free(c->ssl);
        c->ssl = NULL;
    }
    OPENSSL_cleanse(c, sizeof(*c));
    free(c);
    return 0;
}

/* ------------------------------------------------------------------------- */
/* Ephemeral self-signed CA + localhost leaf material for TLS tests           */
/* ------------------------------------------------------------------------- */

typedef struct XbTlsTestMaterial {
    char *cert_pem;
    size_t cert_len;
    char *key_pem;
    size_t key_len;
    char *ca_pem;
    size_t ca_len;
} XbTlsTestMaterial;

static int xb_add_v3_ext(X509 *cert, int nid, const char *value) {
    X509_EXTENSION *ext = X509V3_EXT_conf_nid(NULL, NULL, nid, value);
    if (!ext) return 0;
    int ok = X509_add_ext(cert, ext, -1) == 1;
    X509_EXTENSION_free(ext);
    return ok;
}

static int xb_make_test_ca(EVP_PKEY **out_key, X509 **out_cert) {
    *out_key = NULL;
    *out_cert = NULL;
    EVP_PKEY *pkey = xb_ec_keygen(NID_X9_62_prime256v1);
    if (!pkey) return 0;
    X509 *cert = X509_new();
    if (!cert) {
        EVP_PKEY_free(pkey);
        return 0;
    }
    int ok = 0;
    uint8_t serial_bytes[4];
    if (RAND_bytes(serial_bytes, 4) != 1) goto done;
    uint32_t serial = ((uint32_t)serial_bytes[0] << 24) |
                      ((uint32_t)serial_bytes[1] << 16) |
                      ((uint32_t)serial_bytes[2] << 8) |
                      (uint32_t)serial_bytes[3];
    serial &= 0x7fffffffu;
    if (serial == 0) serial = 1;
    if (X509_set_version(cert, 2) != 1) goto done;
    if (ASN1_INTEGER_set(X509_get_serialNumber(cert), (long)serial) != 1) goto done;
    if (!X509_gmtime_adj(X509_getm_notBefore(cert), -3600)) goto done;
    if (!X509_gmtime_adj(X509_getm_notAfter(cert), 365L * 24L * 3600L)) goto done;
    if (X509_set_pubkey(cert, pkey) != 1) goto done;
    X509_NAME *name = X509_get_subject_name(cert);
    if (!name) goto done;
    if (X509_NAME_add_entry_by_txt(name, "CN", MBSTRING_ASC,
                                   (const unsigned char *)"xb_ossl ephemeral test CA", -1, -1, 0) != 1) goto done;
    if (X509_set_issuer_name(cert, name) != 1) goto done;
    if (!xb_add_v3_ext(cert, NID_basic_constraints, "critical,CA:TRUE")) goto done;
    if (!xb_add_v3_ext(cert, NID_key_usage, "critical,keyCertSign,cRLSign")) goto done;
    if (X509_sign(cert, pkey, EVP_sha256()) <= 0) goto done;
    ok = 1;
done:
    if (!ok) {
        X509_free(cert);
        EVP_PKEY_free(pkey);
        return 0;
    }
    *out_key = pkey;
    *out_cert = cert;
    return 1;
}

static int xb_make_test_leaf(EVP_PKEY *ca_key, X509 *ca_cert,
                             EVP_PKEY **out_key, X509 **out_cert) {
    *out_key = NULL;
    *out_cert = NULL;
    EVP_PKEY *pkey = xb_ec_keygen(NID_X9_62_prime256v1);
    if (!pkey) return 0;
    X509 *cert = X509_new();
    if (!cert) {
        EVP_PKEY_free(pkey);
        return 0;
    }
    int ok = 0;
    uint8_t serial_bytes[4];
    if (RAND_bytes(serial_bytes, 4) != 1) goto done;
    uint32_t serial = ((uint32_t)serial_bytes[0] << 24) |
                      ((uint32_t)serial_bytes[1] << 16) |
                      ((uint32_t)serial_bytes[2] << 8) |
                      (uint32_t)serial_bytes[3];
    serial &= 0x7fffffffu;
    if (serial == 0) serial = 1;
    if (X509_set_version(cert, 2) != 1) goto done;
    if (ASN1_INTEGER_set(X509_get_serialNumber(cert), (long)serial) != 1) goto done;
    if (!X509_gmtime_adj(X509_getm_notBefore(cert), -3600)) goto done;
    if (!X509_gmtime_adj(X509_getm_notAfter(cert), 365L * 24L * 3600L)) goto done;
    if (X509_set_pubkey(cert, pkey) != 1) goto done;
    X509_NAME *name = X509_get_subject_name(cert);
    if (!name) goto done;
    if (X509_NAME_add_entry_by_txt(name, "CN", MBSTRING_ASC,
                                   (const unsigned char *)"localhost", -1, -1, 0) != 1) goto done;
    if (X509_set_issuer_name(cert, X509_get_subject_name(ca_cert)) != 1) goto done;
    if (!xb_add_v3_ext(cert, NID_basic_constraints, "critical,CA:FALSE")) goto done;
    if (!xb_add_v3_ext(cert, NID_key_usage, "critical,digitalSignature,keyEncipherment")) goto done;
    if (!xb_add_v3_ext(cert, NID_ext_key_usage, "serverAuth")) goto done;
    if (!xb_add_v3_ext(cert, NID_subject_alt_name, "DNS:localhost")) goto done;
    if (X509_sign(cert, ca_key, EVP_sha256()) <= 0) goto done;
    ok = 1;
done:
    if (!ok) {
        X509_free(cert);
        EVP_PKEY_free(pkey);
        return 0;
    }
    *out_key = pkey;
    *out_cert = cert;
    return 1;
}

static char *xb_pem_copy(BIO *bio, size_t *out_len) {
    if (!bio || !out_len) return NULL;
    char *data = NULL;
    long n = BIO_get_mem_data(bio, &data);
    if (n <= 0 || !data || n > 65536L) return NULL;
    char *copy = (char *)malloc((size_t)n + 1u);
    if (!copy) return NULL;
    memcpy(copy, data, (size_t)n);
    copy[n] = '\0';
    *out_len = (size_t)n;
    return copy;
}

static void xb_test_material_destroy(XbTlsTestMaterial *m) {
    if (!m) return;
    if (m->cert_pem) {
        OPENSSL_cleanse(m->cert_pem, m->cert_len);
        free(m->cert_pem);
        m->cert_pem = NULL;
    }
    if (m->key_pem) {
        OPENSSL_cleanse(m->key_pem, m->key_len);
        free(m->key_pem);
        m->key_pem = NULL;
    }
    if (m->ca_pem) {
        OPENSSL_cleanse(m->ca_pem, m->ca_len);
        free(m->ca_pem);
        m->ca_pem = NULL;
    }
    OPENSSL_cleanse(m, sizeof(*m));
    free(m);
}

uint64_t xb_tls_test_material_new(void) {
    EVP_PKEY *ca_key = NULL;
    EVP_PKEY *leaf_key = NULL;
    X509 *ca_cert = NULL;
    X509 *leaf_cert = NULL;
    BIO *cbio = NULL;
    BIO *kbio = NULL;
    BIO *cabio = NULL;
    XbTlsTestMaterial *m = NULL;
    uint64_t h = 0;
    if (!xb_make_test_ca(&ca_key, &ca_cert)) goto done;
    if (!xb_make_test_leaf(ca_key, ca_cert, &leaf_key, &leaf_cert)) goto done;
    cbio = BIO_new(BIO_s_mem());
    kbio = BIO_new(BIO_s_mem());
    cabio = BIO_new(BIO_s_mem());
    if (!cbio || !kbio || !cabio) goto done;
    if (PEM_write_bio_X509(cbio, leaf_cert) != 1) goto done;
    if (PEM_write_bio_PrivateKey(kbio, leaf_key, NULL, NULL, 0, NULL, NULL) != 1) goto done;
    if (PEM_write_bio_X509(cabio, ca_cert) != 1) goto done;
    m = (XbTlsTestMaterial *)calloc(1, sizeof(*m));
    if (!m) goto done;
    m->cert_pem = xb_pem_copy(cbio, &m->cert_len);
    m->key_pem = xb_pem_copy(kbio, &m->key_len);
    m->ca_pem = xb_pem_copy(cabio, &m->ca_len);
    if (!m->cert_pem || !m->key_pem || !m->ca_pem) goto done;
    h = xb_table_add(&xb_tls_material_table, m);
    if (h == 0) goto done;
    m = NULL;
done:
    if (m) xb_test_material_destroy(m);
    if (cbio) BIO_free(cbio);
    if (kbio) BIO_free(kbio);
    if (cabio) BIO_free(cabio);
    if (leaf_cert) X509_free(leaf_cert);
    if (leaf_key) EVP_PKEY_free(leaf_key);
    if (ca_cert) X509_free(ca_cert);
    if (ca_key) EVP_PKEY_free(ca_key);
    ERR_clear_error();
    return h;
}

static int64_t xb_test_material_copy(const char *src, size_t len, uint8_t *out, size_t cap) {
    if (!src || !out || len == 0 || len > cap) return -1;
    memcpy(out, src, len);
    return (int64_t)len;
}

int64_t xb_tls_test_material_cert(uint64_t handle, uint8_t *out, size_t cap) {
    XbTlsTestMaterial *m = (XbTlsTestMaterial *)xb_table_get(&xb_tls_material_table, handle);
    if (!m) return -1;
    return xb_test_material_copy(m->cert_pem, m->cert_len, out, cap);
}

int64_t xb_tls_test_material_key(uint64_t handle, uint8_t *out, size_t cap) {
    XbTlsTestMaterial *m = (XbTlsTestMaterial *)xb_table_get(&xb_tls_material_table, handle);
    if (!m) return -1;
    return xb_test_material_copy(m->key_pem, m->key_len, out, cap);
}

int64_t xb_tls_test_material_ca(uint64_t handle, uint8_t *out, size_t cap) {
    XbTlsTestMaterial *m = (XbTlsTestMaterial *)xb_table_get(&xb_tls_material_table, handle);
    if (!m) return -1;
    return xb_test_material_copy(m->ca_pem, m->ca_len, out, cap);
}

int32_t xb_tls_test_material_free(uint64_t handle) {
    XbTlsTestMaterial *m = (XbTlsTestMaterial *)xb_table_take(&xb_tls_material_table, handle);
    if (!m) return 0;
    xb_test_material_destroy(m);
    return 0;
}
