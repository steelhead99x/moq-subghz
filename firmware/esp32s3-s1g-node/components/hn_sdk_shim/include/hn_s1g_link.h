/* C side of the 802.11ah link bring-up. The only C logic left in firmware-esp32s3-s1g-node; see hn_s1g_link.c. */
#ifndef HN_S1G_LINK_H
#define HN_S1G_LINK_H
#include <stdint.h>
#ifdef __cplusplus
extern "C" {
#endif

#define HN_SEC_OPEN 0
#define HN_SEC_OWE 1
#define HN_SEC_SAE 2

typedef struct {
    const char *ssid;       /* NUL terminated, 1..32 bytes */
    const char *passphrase; /* NUL terminated; used for HN_SEC_SAE only */
    int security;           /* HN_SEC_* */
    int use_dhcp;           /* 0: static ip / netmask / gateway below */
    const char *ip;
    const char *netmask;
    const char *gateway;
} hn_link_cfg_t;

/* Blocks until the link and an IP address are up. Aborts on setup failure. */
void hn_net_up(const hn_link_cfg_t *cfg);
/* Signal strength in dBm (mmwlan_get_rssi), or 0 if unavailable. */
int32_t hn_net_rssi(void);
/* 1 when the station is CONNECTED and the IP link is up (0 after a later link-down). */
int hn_net_connected(void);
/* Drop the station and join again, waiting up to wait_ms. 1 on success. */
int hn_net_reconnect(uint32_t wait_ms);

#ifdef __cplusplus
}
#endif
#endif
