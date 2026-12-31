#ifdef _WIN32
#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#include <winsock2.h>
#include <ws2tcpip.h>
typedef SOCKET xb_voice_sock_t;
#define XB_VOICE_INVALID_SOCK INVALID_SOCKET
#define xb_voice_close_sock(s) closesocket(s)
#else
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <sys/socket.h>
#include <unistd.h>
typedef int xb_voice_sock_t;
#define XB_VOICE_INVALID_SOCK (-1)
#define xb_voice_close_sock(s) close(s)
#endif

#include <math.h>
#include <stdint.h>
#include <string.h>

#include <openssl/base.h>
#include <openssl/aead.h>
#include <openssl/crypto.h>
#include <openssl/err.h>
#include <openssl/mem.h>
#include <openssl/rand.h>

#ifndef OPENSSL_IS_AWSLC
#error "voice_control.c requires AWS-LC headers"
#endif
#ifndef BORINGSSL_PREFIX
#error "voice_control.c requires symbol-prefixed AWS-LC headers"
#endif
#if !defined(AWSLC_API_VERSION) || AWSLC_API_VERSION < 38
#error "voice_control.c requires AWS-LC API version >= 38"
#endif
#ifdef OPENSSL_NO_THREADS
#error "voice_control.c requires AWS-LC built with thread support"
#endif

#define XB_VOICE_MAGIC_BYTE          0xFFu
#define XB_VOICE_UUID_LEN            16u
#define XB_VOICE_SECRET_LEN          16u
#define XB_VOICE_IV_LEN              12u
#define XB_VOICE_TAG_LEN             16u
#define XB_VOICE_MAX_OPUS_SIZE       1400u
#define XB_VOICE_MAX_ENC_SIZE        2048u
#define XB_VOICE_MAX_FRAME_SIZE      2100u
#define XB_VOICE_MAX_SESSIONS        1024u
#define XB_VOICE_MAX_POLL_PACKETS    256u
#define XB_VOICE_MAX_WORLD_LEN       128u
#define XB_VOICE_IV_RING_SIZE        16u

#define XB_VOICE_UDP_MIC                  0x01u
#define XB_VOICE_UDP_PLAYER_SOUND         0x02u
#define XB_VOICE_UDP_GROUP_SOUND          0x03u
#define XB_VOICE_UDP_AUTHENTICATE         0x05u
#define XB_VOICE_UDP_AUTHENTICATE_ACK     0x06u
#define XB_VOICE_UDP_PING                 0x07u
#define XB_VOICE_UDP_KEEP_ALIVE           0x08u
#define XB_VOICE_UDP_CONNECTION_CHECK     0x09u
#define XB_VOICE_UDP_CONNECTION_CHECK_ACK 0x0Au

#define XB_VOICE_FLAG_WHISPER        0x01u

#define XB_VOICE_GROUP_NORMAL        0u
#define XB_VOICE_GROUP_OPEN          1u
#define XB_VOICE_GROUP_ISOLATED      2u

#define XB_VOICE_OP_SET_CONFIG       1u
#define XB_VOICE_OP_SET_STATE        2u
#define XB_VOICE_OP_SET_POS          3u
#define XB_VOICE_OP_SET_GROUP        4u
#define XB_VOICE_OP_QUERY_SESSION    5u
#define XB_VOICE_OP_GET_PORT         6u

#define XB_VOICE_AUTH_INNER_LEN      (1u + XB_VOICE_UUID_LEN + XB_VOICE_SECRET_LEN)
#define XB_VOICE_PING_INNER_LEN      (1u + XB_VOICE_UUID_LEN + 8u)

_Static_assert(XB_VOICE_SECRET_LEN <= EVP_AEAD_MAX_KEY_LENGTH, "voice key exceeds EVP_AEAD_MAX_KEY_LENGTH");
_Static_assert(XB_VOICE_IV_LEN <= EVP_AEAD_MAX_NONCE_LENGTH, "voice IV exceeds EVP_AEAD_MAX_NONCE_LENGTH");
_Static_assert(XB_VOICE_TAG_LEN <= EVP_AEAD_MAX_OVERHEAD, "voice tag exceeds EVP_AEAD_MAX_OVERHEAD");

typedef struct {
    double max_voice_distance;
    double whisper_distance;
    double broadcast_range;
    int32_t keep_alive_ms;
    int spectator_interaction;
    int allow_pings;
} XbVoiceConfig;

typedef struct {
    int active;
    int authenticated;
    int connected;
    int has_peer;
    int disabled;
    int can_speak;
    int can_listen;
    int has_pos;
    int is_spectator;
    double x;
    double y;
    double z;
    uint8_t world_len;
    char world[XB_VOICE_MAX_WORLD_LEN];
    int has_group;
    uint8_t group_id[XB_VOICE_UUID_LEN];
    uint8_t group_type;
    int has_mic_seq;
    int64_t max_mic_seq;
    uint64_t mic_seq_window;
    size_t iv_ring_pos;
    size_t iv_ring_count;
    uint8_t iv_ring[XB_VOICE_IV_RING_SIZE][XB_VOICE_IV_LEN];
    uint64_t actor;
    uint8_t uuid[XB_VOICE_UUID_LEN];
    uint8_t secret[XB_VOICE_SECRET_LEN];
    struct sockaddr_storage peer;
    socklen_t peer_len;
} XbVoiceSession;

static xb_voice_sock_t g_voice_sock = XB_VOICE_INVALID_SOCK;
static struct sockaddr_storage g_voice_bind_addr;
static socklen_t g_voice_bind_len = 0;
static XbVoiceSession g_voice_sessions[XB_VOICE_MAX_SESSIONS];
static XbVoiceConfig g_voice_cfg = {
    48.0,  /* max_voice_distance */
    24.0,  /* whisper_distance */
    -1.0,  /* broadcast_range */
    1000,  /* keep_alive_ms */
    0,     /* spectator_interaction */
    1      /* allow_pings */
};

#ifdef _WIN32
static int g_voice_wsa_started = 0;
#endif

static int xb_voice_sockaddr_eq(
    const struct sockaddr_storage *a,
    socklen_t alen,
    const struct sockaddr_storage *b,
    socklen_t blen
) {
    if (alen == 0 || blen == 0) {
        return 0;
    }
    if (a->ss_family != b->ss_family) {
        return 0;
    }
    if (a->ss_family == AF_INET) {
        const struct sockaddr_in *a4 = (const struct sockaddr_in *)a;
        const struct sockaddr_in *b4 = (const struct sockaddr_in *)b;
        return a4->sin_port == b4->sin_port &&
               a4->sin_addr.s_addr == b4->sin_addr.s_addr;
    }
    if (a->ss_family == AF_INET6) {
        const struct sockaddr_in6 *a6 = (const struct sockaddr_in6 *)a;
        const struct sockaddr_in6 *b6 = (const struct sockaddr_in6 *)b;
        return a6->sin6_port == b6->sin6_port &&
               a6->sin6_scope_id == b6->sin6_scope_id &&
               memcmp(&a6->sin6_addr, &b6->sin6_addr, 16) == 0;
    }
    return 0;
}

static int xb_voice_set_nonblocking(xb_voice_sock_t s) {
#ifdef _WIN32
    u_long mode = 1;
    return ioctlsocket(s, FIONBIO, &mode) == 0 ? 1 : 0;
#else
    int flags = fcntl(s, F_GETFL, 0);
    if (flags < 0) {
        return 0;
    }
    return fcntl(s, F_SETFL, flags | O_NONBLOCK) == 0 ? 1 : 0;
#endif
}

static int xb_voice_would_block(void) {
#ifdef _WIN32
    int e = WSAGetLastError();
    return e == WSAEWOULDBLOCK;
#else
    return errno == EAGAIN || errno == EWOULDBLOCK;
#endif
}

static int xb_voice_interrupted(void) {
#ifdef _WIN32
    return WSAGetLastError() == WSAEINTR;
#else
    return errno == EINTR;
#endif
}

static void xb_voice_clear_session(XbVoiceSession *sess) {
    if (!sess) {
        return;
    }
    OPENSSL_cleanse(sess->secret, sizeof(sess->secret));
    memset(sess, 0, sizeof(*sess));
}

static int xb_voice_any_active(void) {
    for (size_t i = 0; i < XB_VOICE_MAX_SESSIONS; i++) {
        if (g_voice_sessions[i].active) {
            return 1;
        }
    }
    return 0;
}

static void xb_voice_close_socket(void) {
    if (g_voice_sock != XB_VOICE_INVALID_SOCK) {
        xb_voice_close_sock(g_voice_sock);
        g_voice_sock = XB_VOICE_INVALID_SOCK;
    }
    memset(&g_voice_bind_addr, 0, sizeof(g_voice_bind_addr));
    g_voice_bind_len = 0;
}

static int xb_voice_parse_bind_addr(
    const char *bind_ip,
    int32_t port,
    struct sockaddr_storage *out_addr,
    socklen_t *out_len
) {
    if (port < 0 || port > 65535 || !out_addr || !out_len) {
        return 0;
    }
    memset(out_addr, 0, sizeof(*out_addr));
    const char *ip = (bind_ip && bind_ip[0] != '\0' && strcmp(bind_ip, "*") != 0)
                         ? bind_ip
                         : "0.0.0.0";

    struct sockaddr_in *a4 = (struct sockaddr_in *)out_addr;
    if (inet_pton(AF_INET, ip, &a4->sin_addr) == 1) {
        a4->sin_family = AF_INET;
        a4->sin_port = htons((uint16_t)port);
        *out_len = (socklen_t)sizeof(struct sockaddr_in);
        return 1;
    }

    struct sockaddr_in6 *a6 = (struct sockaddr_in6 *)out_addr;
    if (inet_pton(AF_INET6, ip, &a6->sin6_addr) == 1) {
        a6->sin6_family = AF_INET6;
        a6->sin6_port = htons((uint16_t)port);
        *out_len = (socklen_t)sizeof(struct sockaddr_in6);
        return 1;
    }

    return 0;
}

static int xb_voice_ensure_socket(const char *bind_ip, int32_t port) {
    struct sockaddr_storage target;
    socklen_t target_len = 0;
    if (!xb_voice_parse_bind_addr(bind_ip, port, &target, &target_len)) {
        return 0;
    }

    if (g_voice_sock != XB_VOICE_INVALID_SOCK &&
        xb_voice_sockaddr_eq(&g_voice_bind_addr, g_voice_bind_len, &target, target_len)) {
        return 1;
    }

#ifdef _WIN32
    if (!g_voice_wsa_started) {
        WSADATA wsa;
        if (WSAStartup(MAKEWORD(2, 2), &wsa) != 0) {
            return 0;
        }
        g_voice_wsa_started = 1;
    }
#endif

    xb_voice_sock_t s = socket(target.ss_family, SOCK_DGRAM, 0);
    if (s == XB_VOICE_INVALID_SOCK) {
        return 0;
    }

    if (!xb_voice_set_nonblocking(s)) {
        xb_voice_close_sock(s);
        return 0;
    }

    if (bind(s, (const struct sockaddr *)&target, target_len) != 0) {
        xb_voice_close_sock(s);
        return 0;
    }

    xb_voice_close_socket();
    g_voice_sock = s;
    g_voice_bind_addr = target;
    g_voice_bind_len = target_len;
    return 1;
}

static int xb_voice_read_varint(
    const uint8_t *buf,
    size_t len,
    size_t *pos,
    int32_t *out
) {
    uint32_t result = 0;
    uint32_t num_read = 0;
    while (*pos < len) {
        uint8_t b = buf[(*pos)++];
        uint32_t val = (uint32_t)(b & 0x7Fu);
        result |= (val << (7u * num_read));
        num_read++;
        if ((b & 0x80u) == 0u) {
            *out = (int32_t)result;
            return 1;
        }
        if (num_read >= 5u) {
            return 0;
        }
    }
    return 0;
}

static size_t xb_voice_write_varint(uint8_t *buf, int32_t v) {
    uint32_t u = (uint32_t)v;
    size_t n = 0;
    for (;;) {
        uint8_t b = (uint8_t)(u & 0x7Fu);
        u >>= 7;
        if (u != 0u) {
            b |= 0x80u;
        }
        buf[n++] = b;
        if (u == 0u) {
            break;
        }
    }
    return n;
}

static uint32_t xb_voice_read_u32_le(const uint8_t *p) {
    return ((uint32_t)p[0]) |
           ((uint32_t)p[1] << 8) |
           ((uint32_t)p[2] << 16) |
           ((uint32_t)p[3] << 24);
}

static void xb_voice_write_u32_le(uint8_t *p, uint32_t v) {
    p[0] = (uint8_t)(v & 0xFFu);
    p[1] = (uint8_t)((v >> 8) & 0xFFu);
    p[2] = (uint8_t)((v >> 16) & 0xFFu);
    p[3] = (uint8_t)((v >> 24) & 0xFFu);
}

static uint64_t xb_voice_read_u64_le(const uint8_t *p) {
    return ((uint64_t)p[0]) |
           ((uint64_t)p[1] << 8) |
           ((uint64_t)p[2] << 16) |
           ((uint64_t)p[3] << 24) |
           ((uint64_t)p[4] << 32) |
           ((uint64_t)p[5] << 40) |
           ((uint64_t)p[6] << 48) |
           ((uint64_t)p[7] << 56);
}

static double xb_voice_read_f64_le(const uint8_t *p) {
    uint64_t bits = xb_voice_read_u64_le(p);
    double v = 0.0;
    memcpy(&v, &bits, sizeof(v));
    return v;
}

static int64_t xb_voice_read_i64_be(const uint8_t *p) {
    uint64_t u = ((uint64_t)p[0] << 56) |
                 ((uint64_t)p[1] << 48) |
                 ((uint64_t)p[2] << 40) |
                 ((uint64_t)p[3] << 32) |
                 ((uint64_t)p[4] << 24) |
                 ((uint64_t)p[5] << 16) |
                 ((uint64_t)p[6] << 8) |
                 ((uint64_t)p[7]);
    int64_t v = 0;
    memcpy(&v, &u, sizeof(v));
    return v;
}

static void xb_voice_write_i64_be(uint8_t *p, int64_t v) {
    uint64_t u = 0;
    memcpy(&u, &v, sizeof(u));
    p[0] = (uint8_t)((u >> 56) & 0xFFu);
    p[1] = (uint8_t)((u >> 48) & 0xFFu);
    p[2] = (uint8_t)((u >> 40) & 0xFFu);
    p[3] = (uint8_t)((u >> 32) & 0xFFu);
    p[4] = (uint8_t)((u >> 24) & 0xFFu);
    p[5] = (uint8_t)((u >> 16) & 0xFFu);
    p[6] = (uint8_t)((u >> 8) & 0xFFu);
    p[7] = (uint8_t)(u & 0xFFu);
}

static void xb_voice_write_f32_be(uint8_t *p, float v) {
    uint32_t u = 0;
    memcpy(&u, &v, sizeof(u));
    p[0] = (uint8_t)((u >> 24) & 0xFFu);
    p[1] = (uint8_t)((u >> 16) & 0xFFu);
    p[2] = (uint8_t)((u >> 8) & 0xFFu);
    p[3] = (uint8_t)(u & 0xFFu);
}

static int xb_voice_iv_seen(const XbVoiceSession *sess, const uint8_t iv[XB_VOICE_IV_LEN]) {
    for (size_t i = 0; i < sess->iv_ring_count; i++) {
        if (CRYPTO_memcmp(sess->iv_ring[i], iv, XB_VOICE_IV_LEN) == 0) {
            return 1;
        }
    }
    return 0;
}

static void xb_voice_iv_record(XbVoiceSession *sess, const uint8_t iv[XB_VOICE_IV_LEN]) {
    memcpy(sess->iv_ring[sess->iv_ring_pos], iv, XB_VOICE_IV_LEN);
    sess->iv_ring_pos = (sess->iv_ring_pos + 1u) % XB_VOICE_IV_RING_SIZE;
    if (sess->iv_ring_count < XB_VOICE_IV_RING_SIZE) {
        sess->iv_ring_count++;
    }
}

static int xb_voice_mic_seq_accept(XbVoiceSession *sess, int64_t seq) {
    if (!sess->has_mic_seq) {
        sess->has_mic_seq = 1;
        sess->max_mic_seq = seq;
        sess->mic_seq_window = 1ULL;
        return 1;
    }
    if (seq > sess->max_mic_seq) {
        uint64_t delta = (uint64_t)seq - (uint64_t)sess->max_mic_seq;
        if (delta >= 64u) {
            sess->mic_seq_window = 1ULL;
        } else {
            sess->mic_seq_window = (sess->mic_seq_window << delta) | 1ULL;
        }
        sess->max_mic_seq = seq;
        return 1;
    }
    uint64_t delta = (uint64_t)sess->max_mic_seq - (uint64_t)seq;
    if (delta >= 64u) {
        return 0;
    }
    uint64_t mask = 1ULL << delta;
    if ((sess->mic_seq_window & mask) != 0ULL) {
        return 0;
    }
    sess->mic_seq_window |= mask;
    return 1;
}

static int xb_voice_world_eq(const XbVoiceSession *a, const XbVoiceSession *b) {
    if (a->world_len != b->world_len) {
        return 0;
    }
    if (a->world_len == 0u) {
        return 1;
    }
    return memcmp(a->world, b->world, a->world_len) == 0;
}

static size_t xb_voice_encode_group_sound(
    uint8_t *out,
    size_t out_cap,
    const uint8_t sender_uuid[XB_VOICE_UUID_LEN],
    const uint8_t *audio,
    size_t audio_len,
    int64_t seq
) {
    /* type(1) + channel_id(16) + sender(16) + varint(<=5) + audio + seq(8) + flags(1) */
    if (out_cap < 1u + XB_VOICE_UUID_LEN * 2u + 5u + audio_len + 8u + 1u) {
        return 0u;
    }
    size_t pos = 0u;
    out[pos++] = XB_VOICE_UDP_GROUP_SOUND;
    memcpy(out + pos, sender_uuid, XB_VOICE_UUID_LEN);
    pos += XB_VOICE_UUID_LEN;
    memcpy(out + pos, sender_uuid, XB_VOICE_UUID_LEN);
    pos += XB_VOICE_UUID_LEN;
    pos += xb_voice_write_varint(out + pos, (int32_t)audio_len);
    if (audio_len > 0u) {
        memcpy(out + pos, audio, audio_len);
        pos += audio_len;
    }
    xb_voice_write_i64_be(out + pos, seq);
    pos += 8u;
    out[pos++] = 0u; /* flags: no category */
    return pos;
}

static size_t xb_voice_encode_player_sound(
    uint8_t *out,
    size_t out_cap,
    const uint8_t sender_uuid[XB_VOICE_UUID_LEN],
    const uint8_t *audio,
    size_t audio_len,
    int64_t seq,
    float distance,
    int whispering
) {
    /* type(1) + channel_id(16) + sender(16) + varint(<=5) + audio + seq(8) + dist(4) + flags(1) */
    if (out_cap < 1u + XB_VOICE_UUID_LEN * 2u + 5u + audio_len + 8u + 4u + 1u) {
        return 0u;
    }
    size_t pos = 0u;
    out[pos++] = XB_VOICE_UDP_PLAYER_SOUND;
    memcpy(out + pos, sender_uuid, XB_VOICE_UUID_LEN);
    pos += XB_VOICE_UUID_LEN;
    memcpy(out + pos, sender_uuid, XB_VOICE_UUID_LEN);
    pos += XB_VOICE_UUID_LEN;
    pos += xb_voice_write_varint(out + pos, (int32_t)audio_len);
    if (audio_len > 0u) {
        memcpy(out + pos, audio, audio_len);
        pos += audio_len;
    }
    xb_voice_write_i64_be(out + pos, seq);
    pos += 8u;
    xb_voice_write_f32_be(out + pos, distance);
    pos += 4u;
    out[pos++] = whispering ? XB_VOICE_FLAG_WHISPER : 0u;
    return pos;
}

static int xb_voice_send_s2c(
    const XbVoiceSession *sess,
    const struct sockaddr_storage *peer,
    socklen_t peer_len,
    const uint8_t *inner,
    size_t inner_len
);

static void xb_voice_handle_mic(
    XbVoiceSession *sender,
    const struct sockaddr_storage *src,
    socklen_t src_len,
    const uint8_t *pt,
    size_t pt_len
) {
    if (!sender->authenticated ||
        !sender->connected ||
        !sender->has_peer ||
        sender->disabled ||
        !sender->can_speak ||
        !xb_voice_sockaddr_eq(&sender->peer, sender->peer_len, src, src_len)) {
        return;
    }

    size_t pos = 1u;
    int32_t audio_len_i = 0;
    if (!xb_voice_read_varint(pt, pt_len, &pos, &audio_len_i)) {
        return;
    }
    if (audio_len_i < 0 || (size_t)audio_len_i > XB_VOICE_MAX_OPUS_SIZE) {
        return;
    }
    size_t audio_len = (size_t)audio_len_i;
    if (pt_len - pos != audio_len + 8u + 1u) {
        return;
    }
    const uint8_t *audio = pt + pos;
    pos += audio_len;
    int64_t seq = xb_voice_read_i64_be(pt + pos);
    pos += 8u;
    uint8_t whisper_byte = pt[pos];
    if (whisper_byte > 1u) {
        return;
    }
    int whispering = (whisper_byte != 0u);

    if (!xb_voice_mic_seq_accept(sender, seq)) {
        return;
    }

    int route_proximity = 1;
    uint8_t frame_inner[XB_VOICE_MAX_ENC_SIZE];

    if (sender->has_group) {
        size_t group_len = xb_voice_encode_group_sound(
            frame_inner,
            sizeof(frame_inner),
            sender->uuid,
            audio,
            audio_len,
            seq
        );
        if (group_len > 0u) {
            for (size_t i = 0; i < XB_VOICE_MAX_SESSIONS; i++) {
                XbVoiceSession *recv = &g_voice_sessions[i];
                if (recv == sender ||
                    !recv->active ||
                    !recv->authenticated ||
                    !recv->connected ||
                    !recv->has_peer ||
                    recv->disabled ||
                    !recv->can_listen ||
                    !recv->has_group ||
                    memcmp(recv->group_id, sender->group_id, XB_VOICE_UUID_LEN) != 0) {
                    continue;
                }
                (void)xb_voice_send_s2c(recv, &recv->peer, recv->peer_len, frame_inner, group_len);
            }
        }
        route_proximity = (sender->group_type == XB_VOICE_GROUP_OPEN);
    }

    if (!route_proximity || !sender->has_pos) {
        return;
    }

    double distance = whispering ? g_voice_cfg.whisper_distance
                                 : g_voice_cfg.max_voice_distance;
    double effective_range = (g_voice_cfg.broadcast_range > 0.0)
                                 ? g_voice_cfg.broadcast_range
                                 : distance;
    double range_sq = effective_range * effective_range;

    size_t sound_len = xb_voice_encode_player_sound(
        frame_inner,
        sizeof(frame_inner),
        sender->uuid,
        audio,
        audio_len,
        seq,
        (float)distance,
        whispering
    );
    if (sound_len == 0u) {
        return;
    }

    for (size_t i = 0; i < XB_VOICE_MAX_SESSIONS; i++) {
        XbVoiceSession *recv = &g_voice_sessions[i];
        if (recv == sender ||
            !recv->active ||
            !recv->authenticated ||
            !recv->connected ||
            !recv->has_peer ||
            recv->disabled ||
            !recv->can_listen) {
            continue;
        }
        /* Already received GroupSound above. */
        if (sender->has_group &&
            recv->has_group &&
            memcmp(recv->group_id, sender->group_id, XB_VOICE_UUID_LEN) == 0) {
            continue;
        }
        /* Isolated group members do not hear external proximity voice. */
        if (recv->has_group && recv->group_type == XB_VOICE_GROUP_ISOLATED) {
            continue;
        }
        if (!recv->has_pos || !xb_voice_world_eq(sender, recv)) {
            continue;
        }
        /* Spectator isolation: when disabled, spectators cannot speak to non-spectators. */
        if (!g_voice_cfg.spectator_interaction && sender->is_spectator && !recv->is_spectator) {
            continue;
        }
        double dx = recv->x - sender->x;
        double dy = recv->y - sender->y;
        double dz = recv->z - sender->z;
        double d2 = dx * dx + dy * dy + dz * dz;
        if (!(d2 <= range_sq)) {
            continue;
        }
        (void)xb_voice_send_s2c(recv, &recv->peer, recv->peer_len, frame_inner, sound_len);
    }

    OPENSSL_cleanse(frame_inner, sizeof(frame_inner));
}

static int xb_voice_decrypt_gcm(
    const uint8_t secret[XB_VOICE_SECRET_LEN],
    const uint8_t *enc,
    size_t enc_len,
    uint8_t *pt_out,
    size_t pt_cap,
    size_t *pt_len_out
) {
    if (!secret || !enc || !pt_len_out) {
        return 0;
    }
    if (enc_len < XB_VOICE_IV_LEN + XB_VOICE_TAG_LEN) {
        return 0;
    }
    size_t ct_len = enc_len - XB_VOICE_IV_LEN - XB_VOICE_TAG_LEN;
    if (ct_len > pt_cap || (ct_len > 0u && !pt_out)) {
        return 0;
    }

    const uint8_t *iv = enc;
    const uint8_t *ct = enc + XB_VOICE_IV_LEN;
    const uint8_t *tag = enc + XB_VOICE_IV_LEN + ct_len;
    uint8_t empty = 0u;
    const uint8_t *ct_ptr = ct_len == 0u ? &empty : ct;
    uint8_t *dst_ptr = ct_len == 0u ? &empty : pt_out;

    ERR_clear_error();
    EVP_AEAD_CTX ctx;
    EVP_AEAD_CTX_zero(&ctx);
    int ok = 0;

    if (EVP_AEAD_CTX_init(
            &ctx,
            EVP_aead_aes_128_gcm(),
            secret,
            XB_VOICE_SECRET_LEN,
            XB_VOICE_TAG_LEN,
            NULL
        ) != 1) {
        goto done;
    }
    if (EVP_AEAD_CTX_open_gather(
            &ctx,
            dst_ptr,
            iv,
            XB_VOICE_IV_LEN,
            ct_ptr,
            ct_len,
            tag,
            XB_VOICE_TAG_LEN,
            &empty,
            0u
        ) != 1) {
        goto done;
    }
    *pt_len_out = ct_len;
    ok = 1;

done:
    EVP_AEAD_CTX_cleanup(&ctx);
    ERR_clear_error();
    if (!ok && pt_out && pt_cap > 0u) {
        OPENSSL_cleanse(pt_out, pt_cap);
    }
    return ok;
}

static int xb_voice_send_s2c(
    const XbVoiceSession *sess,
    const struct sockaddr_storage *peer,
    socklen_t peer_len,
    const uint8_t *inner,
    size_t inner_len
) {
    if (g_voice_sock == XB_VOICE_INVALID_SOCK || !sess || !peer || peer_len == 0) {
        return 0;
    }
    if (inner_len > 0u && !inner) {
        return 0;
    }
    if (inner_len > XB_VOICE_MAX_ENC_SIZE - XB_VOICE_IV_LEN - XB_VOICE_TAG_LEN) {
        return 0;
    }

    size_t enc_len = XB_VOICE_IV_LEN + inner_len + XB_VOICE_TAG_LEN;
    uint8_t frame[XB_VOICE_MAX_FRAME_SIZE];
    size_t pos = 0;
    frame[pos++] = XB_VOICE_MAGIC_BYTE;
    pos += xb_voice_write_varint(frame + pos, (int32_t)enc_len);
    if (pos + enc_len > sizeof(frame)) {
        return 0;
    }

    uint8_t *iv = frame + pos;
    uint8_t *ct = iv + XB_VOICE_IV_LEN;
    size_t seal_cap = inner_len + XB_VOICE_TAG_LEN;
    ERR_clear_error();
    if (RAND_bytes(iv, XB_VOICE_IV_LEN) != 1) {
        ERR_clear_error();
        return 0;
    }

    uint8_t empty = 0u;
    const uint8_t *in_ptr = inner_len == 0u ? &empty : inner;

    EVP_AEAD_CTX ctx;
    EVP_AEAD_CTX_zero(&ctx);
    int ok = 0;
    size_t sealed_len = 0u;

    if (EVP_AEAD_CTX_init(
            &ctx,
            EVP_aead_aes_128_gcm(),
            sess->secret,
            XB_VOICE_SECRET_LEN,
            XB_VOICE_TAG_LEN,
            NULL
        ) != 1) {
        goto done;
    }
    if (EVP_AEAD_CTX_seal(
            &ctx,
            ct,
            &sealed_len,
            seal_cap,
            iv,
            XB_VOICE_IV_LEN,
            in_ptr,
            inner_len,
            &empty,
            0u
        ) != 1 ||
        sealed_len != seal_cap) {
        goto done;
    }
    ok = 1;

done:
    EVP_AEAD_CTX_cleanup(&ctx);
    ERR_clear_error();
    if (!ok) {
        OPENSSL_cleanse(frame, sizeof(frame));
        return 0;
    }

    size_t frame_len = pos + enc_len;
    for (;;) {
#ifdef _WIN32
        int sent = sendto(
            g_voice_sock,
            (const char *)frame,
            (int)frame_len,
            0,
            (const struct sockaddr *)peer,
            (int)peer_len
        );
#else
        ssize_t sent = sendto(
            g_voice_sock,
            frame,
            frame_len,
            0,
            (const struct sockaddr *)peer,
            peer_len
        );
#endif
        if (sent >= 0) {
            return (size_t)sent == frame_len;
        }
        if (xb_voice_interrupted()) {
            continue;
        }
        return 0;
    }
}

static XbVoiceSession *xb_voice_find_by_uuid(const uint8_t uuid[XB_VOICE_UUID_LEN]) {
    for (size_t i = 0; i < XB_VOICE_MAX_SESSIONS; i++) {
        if (g_voice_sessions[i].active &&
            memcmp(g_voice_sessions[i].uuid, uuid, XB_VOICE_UUID_LEN) == 0) {
            return &g_voice_sessions[i];
        }
    }
    return NULL;
}

static XbVoiceSession *xb_voice_find_or_alloc_actor(uint64_t actor) {
    XbVoiceSession *free_slot = NULL;
    for (size_t i = 0; i < XB_VOICE_MAX_SESSIONS; i++) {
        if (g_voice_sessions[i].active) {
            if (g_voice_sessions[i].actor == actor) {
                return &g_voice_sessions[i];
            }
        } else if (!free_slot) {
            free_slot = &g_voice_sessions[i];
        }
    }
    return free_slot;
}

static void xb_voice_handle_datagram(
    const uint8_t *raw,
    size_t raw_len,
    const struct sockaddr_storage *src,
    socklen_t src_len
) {
    if (raw_len < 1u + XB_VOICE_UUID_LEN + 1u + XB_VOICE_IV_LEN + XB_VOICE_TAG_LEN) {
        return;
    }
    if (raw[0] != XB_VOICE_MAGIC_BYTE) {
        return;
    }

    const uint8_t *uuid = raw + 1u;
    size_t pos = 1u + XB_VOICE_UUID_LEN;
    int32_t enc_len_i = 0;
    if (!xb_voice_read_varint(raw, raw_len, &pos, &enc_len_i)) {
        return;
    }
    if (enc_len_i < (int32_t)(XB_VOICE_IV_LEN + XB_VOICE_TAG_LEN) ||
        (size_t)enc_len_i > XB_VOICE_MAX_ENC_SIZE) {
        return;
    }
    size_t enc_len = (size_t)enc_len_i;
    if (enc_len != raw_len - pos) {
        return;
    }

    XbVoiceSession *sess = xb_voice_find_by_uuid(uuid);
    if (!sess) {
        return;
    }

    const uint8_t *enc = raw + pos;
    const uint8_t *iv = enc;
    if (xb_voice_iv_seen(sess, iv)) {
        return;
    }

    uint8_t pt[XB_VOICE_MAX_ENC_SIZE];
    size_t pt_len = 0;
    if (!xb_voice_decrypt_gcm(sess->secret, enc, enc_len, pt, sizeof(pt), &pt_len)) {
        return;
    }
    if (pt_len == 0) {
        OPENSSL_cleanse(pt, sizeof(pt));
        return;
    }

    /* Record IV only after GCM verification succeeds to prevent unauthenticated poisoning. */
    xb_voice_iv_record(sess, iv);

    uint8_t pkt_type = pt[0];
    if (pkt_type == XB_VOICE_UDP_MIC) {
        xb_voice_handle_mic(sess, src, src_len, pt, pt_len);
    } else if (pkt_type == XB_VOICE_UDP_AUTHENTICATE) {
        if (pt_len == XB_VOICE_AUTH_INNER_LEN &&
            memcmp(pt + 1u, sess->uuid, XB_VOICE_UUID_LEN) == 0 &&
            CRYPTO_memcmp(pt + 1u + XB_VOICE_UUID_LEN, sess->secret, XB_VOICE_SECRET_LEN) == 0) {
            sess->authenticated = 1;
            sess->has_peer = 1;
            sess->peer = *src;
            sess->peer_len = src_len;
            uint8_t ack = XB_VOICE_UDP_AUTHENTICATE_ACK;
            (void)xb_voice_send_s2c(sess, src, src_len, &ack, 1u);
        }
    } else if (pkt_type == XB_VOICE_UDP_CONNECTION_CHECK) {
        if (pt_len == 1u &&
            sess->authenticated &&
            sess->has_peer &&
            xb_voice_sockaddr_eq(&sess->peer, sess->peer_len, src, src_len)) {
            sess->connected = 1;
            uint8_t ack = XB_VOICE_UDP_CONNECTION_CHECK_ACK;
            (void)xb_voice_send_s2c(sess, src, src_len, &ack, 1u);
        }
    } else if (pkt_type == XB_VOICE_UDP_PING) {
        if (g_voice_cfg.allow_pings &&
            pt_len == XB_VOICE_PING_INNER_LEN &&
            sess->authenticated &&
            sess->has_peer &&
            xb_voice_sockaddr_eq(&sess->peer, sess->peer_len, src, src_len)) {
            (void)xb_voice_send_s2c(sess, src, src_len, pt, XB_VOICE_PING_INNER_LEN);
        }
    } else if (pkt_type == XB_VOICE_UDP_KEEP_ALIVE) {
        if (pt_len == 1u &&
            sess->authenticated &&
            sess->has_peer &&
            xb_voice_sockaddr_eq(&sess->peer, sess->peer_len, src, src_len)) {
            /* Authenticated keepalive accepted; control-plane only. */
        }
    }

    OPENSSL_cleanse(pt, pt_len);
}

int32_t xb_hot_voice_register(
    uint64_t actor,
    const uint8_t *uuid,
    size_t uuid_len,
    const char *bind_ip,
    int32_t port,
    uint8_t *secret_out,
    size_t secret_cap
) {
    if (!uuid || uuid_len != XB_VOICE_UUID_LEN || !secret_out || secret_cap < XB_VOICE_SECRET_LEN) {
        return 0;
    }
    if (!xb_voice_ensure_socket(bind_ip, port)) {
        return 0;
    }

    XbVoiceSession *sess = xb_voice_find_or_alloc_actor(actor);
    if (!sess) {
        if (!xb_voice_any_active()) {
            xb_voice_close_socket();
        }
        return 0;
    }

    uint8_t secret[XB_VOICE_SECRET_LEN];
    ERR_clear_error();
    if (RAND_bytes(secret, XB_VOICE_SECRET_LEN) != 1) {
        ERR_clear_error();
        OPENSSL_cleanse(secret, sizeof(secret));
        if (!xb_voice_any_active()) {
            xb_voice_close_socket();
        }
        return 0;
    }
    ERR_clear_error();

    xb_voice_clear_session(sess);
    sess->active = 1;
    sess->can_speak = 1;
    sess->can_listen = 1;
    sess->actor = actor;
    memcpy(sess->uuid, uuid, XB_VOICE_UUID_LEN);
    memcpy(sess->secret, secret, XB_VOICE_SECRET_LEN);
    memcpy(secret_out, secret, XB_VOICE_SECRET_LEN);
    OPENSSL_cleanse(secret, sizeof(secret));
    return 1;
}

static XbVoiceSession *xb_voice_find_by_actor(uint64_t actor) {
    for (size_t i = 0; i < XB_VOICE_MAX_SESSIONS; i++) {
        if (g_voice_sessions[i].active && g_voice_sessions[i].actor == actor) {
            return &g_voice_sessions[i];
        }
    }
    return NULL;
}

int32_t xb_hot_voice_control(
    uint32_t op,
    uint64_t actor,
    const uint8_t *data,
    size_t data_len,
    uint8_t *out,
    size_t out_cap
) {
    if (op == XB_VOICE_OP_SET_CONFIG) {
        if (!data || data_len != 32u) {
            return 0;
        }
        double max_dist = xb_voice_read_f64_le(data);
        double whisper_dist = xb_voice_read_f64_le(data + 8u);
        double broadcast = xb_voice_read_f64_le(data + 16u);
        int32_t keep_alive = (int32_t)xb_voice_read_u32_le(data + 24u);
        uint8_t spec = data[28u];
        uint8_t pings = data[29u];
        if (!isfinite(max_dist) || max_dist <= 0.0 ||
            !isfinite(whisper_dist) || whisper_dist <= 0.0 ||
            !isfinite(broadcast) ||
            spec > 1u || pings > 1u) {
            return 0;
        }
        if (keep_alive < 250) {
            keep_alive = 250;
        } else if (keep_alive > 10000) {
            keep_alive = 10000;
        }
        g_voice_cfg.max_voice_distance = max_dist;
        g_voice_cfg.whisper_distance = whisper_dist;
        g_voice_cfg.broadcast_range = broadcast;
        g_voice_cfg.keep_alive_ms = keep_alive;
        g_voice_cfg.spectator_interaction = (spec != 0u);
        g_voice_cfg.allow_pings = (pings != 0u);
        return 1;
    }

    if (op == XB_VOICE_OP_GET_PORT) {
        if (!out || out_cap < 4u || g_voice_sock == XB_VOICE_INVALID_SOCK) {
            return 0;
        }
        struct sockaddr_storage local;
        socklen_t local_len = (socklen_t)sizeof(local);
        memset(&local, 0, sizeof(local));
        if (getsockname(g_voice_sock, (struct sockaddr *)&local, &local_len) != 0) {
            return 0;
        }
        uint32_t port = 0u;
        if (local.ss_family == AF_INET) {
            port = (uint32_t)ntohs(((const struct sockaddr_in *)&local)->sin_port);
        } else if (local.ss_family == AF_INET6) {
            port = (uint32_t)ntohs(((const struct sockaddr_in6 *)&local)->sin6_port);
        } else {
            return 0;
        }
        xb_voice_write_u32_le(out, port);
        return 1;
    }

    XbVoiceSession *sess = xb_voice_find_by_actor(actor);
    if (!sess) {
        if (op == XB_VOICE_OP_QUERY_SESSION && out && out_cap >= 4u) {
            out[0] = 0u;
            out[1] = 0u;
            out[2] = 0u;
            out[3] = 0u;
            return 1;
        }
        return 0;
    }

    if (op == XB_VOICE_OP_SET_STATE) {
        if (!data || data_len != 4u) {
            return 0;
        }
        if (data[0] > 1u || data[1] > 1u || data[2] > 1u || data[3] > 1u) {
            return 0;
        }
        sess->disabled = (data[0] != 0u);
        sess->can_speak = (data[1] != 0u);
        sess->can_listen = (data[2] != 0u);
        sess->is_spectator = (data[3] != 0u);
        return 1;
    }

    if (op == XB_VOICE_OP_SET_POS) {
        if (!data || data_len < 26u) {
            return 0;
        }
        double x = xb_voice_read_f64_le(data);
        double y = xb_voice_read_f64_le(data + 8u);
        double z = xb_voice_read_f64_le(data + 16u);
        uint8_t spec = data[24u];
        uint8_t wlen = data[25u];
        if (!isfinite(x) || !isfinite(y) || !isfinite(z) ||
            spec > 1u || wlen > XB_VOICE_MAX_WORLD_LEN ||
            data_len != 26u + (size_t)wlen) {
            return 0;
        }
        sess->x = x;
        sess->y = y;
        sess->z = z;
        sess->is_spectator = (spec != 0u);
        sess->world_len = wlen;
        if (wlen > 0u) {
            memcpy(sess->world, data + 26u, wlen);
        }
        sess->has_pos = 1;
        return 1;
    }

    if (op == XB_VOICE_OP_SET_GROUP) {
        if (data_len == 0u) {
            sess->has_group = 0;
            memset(sess->group_id, 0, XB_VOICE_UUID_LEN);
            sess->group_type = XB_VOICE_GROUP_NORMAL;
            return 1;
        }
        if (!data || data_len != XB_VOICE_UUID_LEN + 1u) {
            return 0;
        }
        uint8_t gtype = data[XB_VOICE_UUID_LEN];
        if (gtype > XB_VOICE_GROUP_ISOLATED) {
            return 0;
        }
        sess->has_group = 1;
        memcpy(sess->group_id, data, XB_VOICE_UUID_LEN);
        sess->group_type = gtype;
        return 1;
    }

    if (op == XB_VOICE_OP_QUERY_SESSION) {
        if (!out || out_cap < 4u) {
            return 0;
        }
        out[0] = (uint8_t)(sess->active ? 1u : 0u);
        out[1] = (uint8_t)(sess->authenticated ? 1u : 0u);
        out[2] = (uint8_t)(sess->connected ? 1u : 0u);
        out[3] = (uint8_t)(sess->disabled ? 1u : 0u);
        return 1;
    }

    return 0;
}

void xb_hot_voice_forget(uint64_t actor) {
    for (size_t i = 0; i < XB_VOICE_MAX_SESSIONS; i++) {
        if (g_voice_sessions[i].active && g_voice_sessions[i].actor == actor) {
            xb_voice_clear_session(&g_voice_sessions[i]);
        }
    }
    if (!xb_voice_any_active()) {
        xb_voice_close_socket();
    }
}

void xb_hot_voice_poll(void) {
    if (g_voice_sock == XB_VOICE_INVALID_SOCK) {
        return;
    }

    uint8_t buf[XB_VOICE_MAX_FRAME_SIZE];
    for (size_t count = 0; count < XB_VOICE_MAX_POLL_PACKETS; count++) {
        struct sockaddr_storage src;
        socklen_t src_len = (socklen_t)sizeof(src);
        memset(&src, 0, sizeof(src));

#ifdef _WIN32
        int n = recvfrom(
            g_voice_sock,
            (char *)buf,
            (int)sizeof(buf),
            0,
            (struct sockaddr *)&src,
            &src_len
        );
#else
        ssize_t n = recvfrom(
            g_voice_sock,
            buf,
            sizeof(buf),
            0,
            (struct sockaddr *)&src,
            &src_len
        );
#endif
        if (n < 0) {
            if (xb_voice_interrupted()) {
                continue;
            }
            if (xb_voice_would_block()) {
                break;
            }
            break;
        }
        if (n > 0) {
            xb_voice_handle_datagram(buf, (size_t)n, &src, src_len);
        }
    }
}

void xb_hot_voice_shutdown(void) {
    for (size_t i = 0; i < XB_VOICE_MAX_SESSIONS; i++) {
        xb_voice_clear_session(&g_voice_sessions[i]);
    }
    xb_voice_close_socket();
#ifdef _WIN32
    if (g_voice_wsa_started) {
        WSACleanup();
        g_voice_wsa_started = 0;
    }
#endif
}
