/* C interface of s1g-node-core (Rust staticlib). Hand-maintained; keep in sync with src/ffi.rs.
 * Pointers in hn_object_t stay valid until the next call on the same node. */
#ifndef S1G_NODE_CORE_H
#define S1G_NODE_CORE_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define HN_OK          0
#define HN_OBJECT      1
#define HN_ERR_ARG    (-1)
#define HN_ERR_AUTH   (-2)  /* object complete, AEAD tag did not verify */
#define HN_ERR_BADOBJ (-3)  /* object complete, too short for ObjHdr */
#define HN_ERR_WIRE   (-5)  /* empty or oversize object */
#define HN_ERR_REPLAY (-6)  /* authentic object whose frame_no was already seen under this salt: replayed, not delivered */

#define HN_SALT_LEN 12
#define HN_MAX_FRAME 255

typedef struct hn_node hn_node_t;

typedef struct {
    uint8_t key_in[32];
    uint8_t has_key_in;
    uint8_t key_out[32];
    uint8_t has_key_out;
    uint8_t salt_out[HN_SALT_LEN]; /* random per boot */
    uint8_t fec_k;                 /* 0 = no FEC, 1..15 data frames per parity frame */
    uint32_t gop;                  /* objects per group for hn_publish, 0 = 1; above 256 hn_node_new returns NULL (object number is one byte) */
} hn_config_t;

typedef struct {
    uint16_t group;
    uint8_t obj;
    uint8_t recovered;   /* data frames rebuilt from parity */
    uint8_t key_frame;
    uint32_t frame_no;
    uint64_t cap_us;     /* publisher time, microseconds since its boot */
    uint32_t enc_us;
    const uint8_t *au;   /* the JPEG bytes */
    size_t au_len;
} hn_object_t;

typedef struct {
    uint32_t frames_ok, frames_bad, frames_dup, objects, recovered_frags, dropped_incomplete;
    uint32_t auth_fail, bad_object, sent_objects, sent_frames;
} hn_stats_t;

typedef struct {
    uint16_t group;
    uint8_t obj, idx, nfrag, parity;
    uint16_t objlen;
} hn_frame_info_t;

typedef void (*hn_frame_cb)(const uint8_t *frame, size_t len, void *user);

hn_node_t *hn_node_new(const hn_config_t *cfg);
void hn_node_free(hn_node_t *n);

/* Carry the full 12 byte salt on every sealed object, not only object 0, so a receiver that joins
 * mid-group can derive the key. Off (0) keeps the legacy layout. Receivers accept both. */
void hn_node_carry_full_salt(hn_node_t *n, uint8_t on);

/* Wrap one access unit as the next object, seal (if key_out), fragment, call cb per frame.
 * Returns frame count (>0) or HN_ERR_*. group_out / obj_out may be NULL. */
int hn_publish(hn_node_t *n, uint64_t cap_us, uint32_t enc_us, const uint8_t *au, size_t au_len,
               hn_frame_cb cb, void *user, uint16_t *group_out, uint8_t *obj_out);

/* Feed one received frame. HN_OBJECT with *out filled, HN_OK while pending, or HN_ERR_*. */
int hn_rx_push(hn_node_t *n, const uint8_t *frame, size_t len, hn_object_t *out);

void hn_stats(const hn_node_t *n, hn_stats_t *out);

/* Validate a frame without a node (relay pass-through uses this for its cache). 1 ok, 0 not ours. */
int hn_frame_peek(const uint8_t *frame, size_t len, hn_frame_info_t *info);

const char *hn_backend(void); /* "rind" or "rustcrypto" */

#ifdef __cplusplus
}
#endif
#endif
