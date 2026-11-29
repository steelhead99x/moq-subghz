/* Shared helpers for the 802.11ah node apps. */
#ifndef HN_COMMON_H
#define HN_COMMON_H

#include <stdint.h>
#include <stddef.h>
#include <stdbool.h>
#include <stdio.h>
#include <netinet/in.h>
#include "hn_local_config.h"
#include "s1g_node_core.h"

#ifdef __cplusplus
extern "C" {
#endif

#define HN_MAX_ENDPOINTS 8
#define HN_JOIN_MAGIC "HNJ1" /* subscriber -> relay: replay the cached group to me */

/* Bring up the 802.11ah STA link exactly like the SDK's sta_connect/web_camera_serve examples:
 * mmhal_init, mmwlan_init, country list "US", mmipal_init, mmwlan_sta_enable, wait for link.
 * Blocks until the link and an IP address are up. Never touches TX power or regulatory data. */
void hn_net_up(void);

/* Signal strength in dBm (mmwlan_get_rssi), or 0 if unavailable. */
int32_t hn_net_rssi(void);
/* 1 when the station is CONNECTED and the IP link is up. */
int hn_net_connected(void);
/* Drop the station and join again, waiting up to wait_ms. 1 on success. */
int hn_net_reconnect(uint32_t wait_ms);

/* 64 hex chars -> 32 bytes. false if malformed. */
bool hn_hex32(const char *hex, uint8_t out[32]);

/* "a.b.c.d:port,a.b.c.d:port" -> endpoints. Returns count, or -1 if malformed. */
int hn_parse_endpoints(const char *s, struct sockaddr_in *out, int max);

/* UDP socket bound to `port` (0 = unbound) with a receive timeout in ms. -1 on failure. */
int hn_udp_socket(uint16_t port, int rx_timeout_ms);

/* Fill buf with hardware random bytes (RF is on, so this is a true source). */
void hn_random(uint8_t *buf, size_t len);

/* Microseconds since boot. */
uint64_t hn_now_us(void);

/* Report lines, formats in wsbench/src/lib.rs. */
void hn_line_link(const char *metric, long long value, const char *unit);
void hn_line_relay(const char *role, const char *mode, const char *metric, long long value, const char *unit);

#ifdef __cplusplus
}
#endif
#endif
