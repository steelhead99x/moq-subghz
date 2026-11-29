/*
 * 802.11ah STA bring-up over the vendor SDK: the one piece of the node apps that stays C.
 *
 * Why C: the SDK's public API is built for C callers. mmwlan_sta_args and mmipal_init_args must be
 * initialised with the SDK's own MMWLAN_STA_ARGS_INIT / MMIPAL_INIT_ARGS_DEFAULT macros (the SDK
 * documents this for forward compatibility: new fields get defaults), the channel list comes from
 * an SDK-internal C table (mmwlan_regdb.def, included as source), and MMOSAL_ASSERT and the
 * semaphore helpers are macros over SDK internals. bindgen cannot expose initialiser macros or
 * the .def table, and hand-copying the struct layouts would break silently on an SDK update.
 * Everything that is not the SDK (config, sockets, camera, relay, publisher and subscriber logic)
 * is Rust; Rust hands this file a plain struct and calls hn_net_up / hn_net_rssi.
 *
 * Sequence follows the SDK examples sta_connect and web_camera_serve: mmhal_init, mmwlan_init,
 * country list "US", mmipal_init, mmwlan_sta_enable, wait for the link. Original code that only
 * calls the SDK's public API; no SDK source is copied here. It sets no TX power, changes no
 * regulatory data beyond selecting the "US" list from the SDK's own database, and sends nothing
 * except what the IP stack sends.
 */
#include <stdio.h>
#include <string.h>
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"
#include "mmhal.h"
#include "mmosal.h"
#include "mmwlan.h"
#include "mmipal.h"
#include "mmwlan_regdb.def"
#include "hn_s1g_link.h"

#ifndef COUNTRY_CODE
#error COUNTRY_CODE must be defined (the project CMakeLists.txt defines it as "US")
#endif

static struct mmosal_semb *g_link_up;
/* 2 = CONNECTED, the third name in sta_status_cb (DISABLED, CONNECTING, CONNECTED). */
static volatile int g_sta_state;
static volatile int g_ip_up;
static struct mmwlan_sta_args g_sta;
static int g_sta_ready;

static void sta_status_cb(enum mmwlan_sta_state s)
{
    static const char *names[] = { "DISABLED", "CONNECTING", "CONNECTED" };
    /* The SDK enum may grow: never index past the table. */
    const char *name = ((unsigned)s < sizeof(names) / sizeof(names[0])) ? names[s] : "?";
    g_sta_state = (int)s;
    printf("STA state: %s (%u)\n", name, (unsigned)s);
}

static void link_status_cb(const struct mmipal_link_status *ls)
{
    if (ls->link_state == MMIPAL_LINK_UP) {
        printf("Link up, ip %s netmask %s gateway %s\n", ls->ip_addr, ls->netmask, ls->gateway);
        g_ip_up = 1;
        mmosal_semb_give(g_link_up);
    } else {
        g_ip_up = 0;
        printf("Link down\n");
    }
}

void hn_net_up(const hn_link_cfg_t *cfg)
{
    g_link_up = mmosal_semb_create("hn_link_up");
    MMOSAL_ASSERT(g_link_up != NULL);

    mmhal_init();
    mmwlan_init();

    const struct mmwlan_s1g_channel_list *cl =
        mmwlan_lookup_regulatory_domain(get_regulatory_db(), COUNTRY_CODE);
    if (cl == NULL) {
        printf("No regulatory domain for %s\n", COUNTRY_CODE);
        MMOSAL_ASSERT(false);
    }
    MMOSAL_ASSERT(mmwlan_set_channel_list(cl) == MMWLAN_SUCCESS);

    struct mmipal_init_args ia = MMIPAL_INIT_ARGS_DEFAULT;
    if (cfg->use_dhcp) {
        ia.mode = MMIPAL_DHCP;
    } else {
        ia.mode = MMIPAL_STATIC;
        (void)mmosal_safer_strcpy(ia.ip_addr, cfg->ip, sizeof(ia.ip_addr));
        (void)mmosal_safer_strcpy(ia.netmask, cfg->netmask, sizeof(ia.netmask));
        (void)mmosal_safer_strcpy(ia.gateway_addr, cfg->gateway, sizeof(ia.gateway_addr));
    }
    if (mmipal_init(&ia) != MMIPAL_SUCCESS) {
        printf("mmipal_init failed\n");
        MMOSAL_ASSERT(false);
    }
    mmipal_set_link_status_callback(link_status_cb);

    struct mmwlan_version v;
    if (mmwlan_get_version(&v) == MMWLAN_SUCCESS) {
        printf("vendor firmware %s, morselib %s, chip id 0x%lx\n", v.morse_fw_version,
               v.morselib_version, (unsigned long)v.morse_chip_id);
    }

    struct mmwlan_sta_args sa = MMWLAN_STA_ARGS_INIT;
    sa.ssid_len = strlen(cfg->ssid);
    MMOSAL_ASSERT(sa.ssid_len > 0 && sa.ssid_len <= sizeof(sa.ssid));
    memcpy(sa.ssid, cfg->ssid, sa.ssid_len);
    switch (cfg->security) {
    case HN_SEC_SAE:
        sa.security_type = MMWLAN_SAE;
        sa.passphrase_len = strlen(cfg->passphrase);
        MMOSAL_ASSERT(sa.passphrase_len <= MMWLAN_PASSPHRASE_MAXLEN);
        memcpy(sa.passphrase, cfg->passphrase, sa.passphrase_len);
        break;
    case HN_SEC_OWE:
        sa.security_type = MMWLAN_OWE;
        break;
    default:
        sa.security_type = MMWLAN_OPEN;
        break;
    }
    printf("Connecting to SSID \"%s\" (country %s); this can take ~30 s\n", cfg->ssid, COUNTRY_CODE);
    g_sta = sa;
    g_sta_ready = 1;
    enum mmwlan_status st = mmwlan_sta_enable(&sa, sta_status_cb);
    MMOSAL_ASSERT(st == MMWLAN_SUCCESS);

    while (!mmosal_semb_wait(g_link_up, 60000)) {
        printf("Still waiting for the 802.11ah link...\n");
    }
}

int32_t hn_net_rssi(void)
{
    return mmwlan_get_rssi();
}

int hn_net_connected(void)
{
    return g_ip_up && g_sta_state == 2;
}

int hn_net_reconnect(uint32_t wait_ms)
{
    enum mmwlan_status st;
    if (!g_sta_ready) return 0;
    g_ip_up = 0;
    (void)mmwlan_sta_disable();
    vTaskDelay(100); /* tick is 1 ms (hn_abi_check_net.c) */
    st = mmwlan_sta_enable(&g_sta, sta_status_cb);
    printf("link lost: sta_enable status %d, waiting %u ms\n", (int)st, (unsigned)wait_ms);
    if (st != MMWLAN_SUCCESS) return 0;
    while (wait_ms > 0) {
        uint32_t step = wait_ms < 100 ? wait_ms : 100;
        if (hn_net_connected()) return 1;
        vTaskDelay(step);
        wait_ms -= step;
    }
    return hn_net_connected();
}
