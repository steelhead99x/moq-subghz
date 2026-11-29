/* Flat C API over ESP-WIFI-MESH for the Rust `mesh` feature (hn-platform/src/mesh.rs).
 * Compiled only when HN_MESH=1 is set in the build environment (build.sh --mesh). */
#pragma once
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct {
    const char *router_ssid;     /* the 2.4 GHz AP the root joins */
    const char *router_password; /* "" for an open AP */
    const char *ap_password;     /* mesh AP WPA2-PSK passphrase */
    uint8_t mesh_id[6];
    uint8_t channel;             /* 1..11 (US) */
    uint8_t max_layer;           /* 1..6 */
    int32_t is_root;             /* 1: fixed root */
} hn_mesh_cfg_t;

typedef struct {
    int32_t started;
    int32_t parent_connected;
    int32_t is_root;
    int32_t layer;
    int32_t got_ip;              /* root only: the station netif has an address */
    int32_t routing_table_size;
    int32_t parent_rssi;         /* dBm of the mesh parent link, 0 if unknown */
    uint32_t root_ip_be;         /* root only: its IPv4 address, network byte order */
    uint32_t events;             /* total mesh events seen */
    uint32_t parent_disconnects;
    uint32_t default_netif_restores;
} hn_mesh_status_t;

/* Send modes. */
enum { HN_MESH_TO_ROOT = 0, HN_MESH_TO_IP = 1, HN_MESH_TO_MAC = 2, HN_MESH_BROADCAST = 3 };

/* esp_err_t of the first failing step, 0 on success. Call after the 802.11ah link is up (mmipal
 * owns lwIP initialisation, see the doc). Starts Wi-Fi in the mesh netif configuration. */
int32_t hn_mesh_start(const hn_mesh_cfg_t *cfg);
void hn_mesh_status(hn_mesh_status_t *out);
/* Keep the 802.11ah netif as lwIP default netif (cheap; call about once a second). */
void hn_mesh_keep_default_netif(void);

/* Resolve an IPv4 host name with lwIP's resolver (blocking). 0 on success, ip in network byte order. */
int32_t hn_resolve_ipv4(const char *name, uint32_t *ip_be);

/* esp_mesh_send. `ip_be`/`port` for HN_MESH_TO_IP, `mac` for HN_MESH_TO_MAC. Non-blocking.
 * Returns esp_err_t (0 = queued). */
int32_t hn_mesh_send(uint32_t mode, const uint8_t *data, uint16_t len, const uint8_t mac[6], uint32_t ip_be, uint16_t port);
/* esp_mesh_recv: data addressed to this node. Returns bytes (0 timeout, <0 error). */
int32_t hn_mesh_recv(uint8_t *buf, uint16_t cap, uint32_t timeout_ms, uint8_t from_mac[6]);
/* esp_mesh_recv_toDS (root only): packets children addressed to an external IP.
 * Returns bytes (0 timeout, <0 error). */
int32_t hn_mesh_recv_tods(uint8_t *buf, uint16_t cap, uint32_t timeout_ms, uint8_t from_mac[6], uint32_t *to_ip_be, uint16_t *to_port);

#ifdef __cplusplus
}
#endif
