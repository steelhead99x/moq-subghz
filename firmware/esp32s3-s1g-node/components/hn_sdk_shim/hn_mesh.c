/*
 * ESP-WIFI-MESH bring-up for the Rust `mesh` feature. Written against the public ESP-IDF 5.1
 * API (esp_mesh.h, esp_wifi.h, esp_netif.h); follows the IDF example examples/mesh/
 * internal_communication for the call order. Why C: WIFI_INIT_CONFIG_DEFAULT() and
 * MESH_INIT_CONFIG_DEFAULT() are initialiser macros over Kconfig values, and mesh_cfg_t holds
 * unions; a hand-copied Rust layout would break silently on an IDF update (same reasoning as
 * hn_s1g_link.c). Rust owns everything else (framing, time, routing decisions, telemetry).
 *
 * Radio rules kept here: country code "US" (channels 1..11), no esp_wifi_set_max_tx_power call
 * (the default TX power stays), WPA2-PSK on the mesh AP, mesh IE encrypted (IDF default).
 *
 * Coexistence with the 802.11ah netif (mmipal): mmipal owns tcpip_init and makes its own netif the
 * lwIP default. esp_netif_init() here only skips tcpip_init if lwIP is already running, so this
 * MUST run after hn_net_up() (the 802.11ah link bring-up), never before. ESP-IDF then makes the
 * mesh station netif the default route when it comes up; we put the 802.11ah netif back.
 */
#include <string.h>
#include "esp_err.h"
#include "esp_event.h"
#include "esp_mac.h"
#include "esp_mesh.h"
#include "esp_netif.h"
#include "esp_wifi.h"
#include "nvs_flash.h"
#include "lwip/netif.h"
#include "lwip/tcpip.h"
#include "lwip/netdb.h"
#include "lwip/sockets.h"
#include <stddef.h>
#include "freertos/FreeRTOS.h"
#include "hn_mesh.h"

static hn_mesh_status_t g_st;
static esp_netif_t *g_netif_sta;
static struct netif *g_s1g_netif;

static void set_default_cb(void *arg)
{
    (void)arg;
    if (g_s1g_netif != NULL && netif_default != g_s1g_netif) {
        netif_set_default(g_s1g_netif);
        g_st.default_netif_restores++;
    }
}

void hn_mesh_keep_default_netif(void)
{
    if (g_s1g_netif != NULL && netif_default != g_s1g_netif) {
        (void)tcpip_callback(set_default_cb, NULL);
    }
}

static void mesh_event_handler(void *arg, esp_event_base_t base, int32_t id, void *data)
{
    (void)arg; (void)base;
    g_st.events++;
    switch (id) {
    case MESH_EVENT_STARTED:
        g_st.started = 1;
        g_st.layer = esp_mesh_get_layer();
        break;
    case MESH_EVENT_STOPPED:
        g_st.started = 0;
        g_st.parent_connected = 0;
        break;
    case MESH_EVENT_PARENT_CONNECTED: {
        g_st.parent_connected = 1;
        g_st.layer = esp_mesh_get_layer();
        g_st.is_root = esp_mesh_is_root();
        if (g_st.is_root && g_netif_sta != NULL) {
            /* Only the root runs DHCP on the station netif (esp_mesh.h, mesh IP network layer). */
            (void)esp_netif_dhcpc_stop(g_netif_sta);
            (void)esp_netif_dhcpc_start(g_netif_sta);
        }
        hn_mesh_keep_default_netif();
        break;
    }
    case MESH_EVENT_PARENT_DISCONNECTED:
        g_st.parent_connected = 0;
        g_st.parent_disconnects++;
        g_st.layer = esp_mesh_get_layer();
        g_st.got_ip = 0;
        break;
    case MESH_EVENT_LAYER_CHANGE:
        g_st.layer = esp_mesh_get_layer();
        break;
    case MESH_EVENT_ROUTING_TABLE_ADD:
    case MESH_EVENT_ROUTING_TABLE_REMOVE:
        g_st.routing_table_size = esp_mesh_get_routing_table_size();
        break;
    case MESH_EVENT_TODS_STATE:
        break;
    default:
        break;
    }
    (void)data;
}

static void ip_event_handler(void *arg, esp_event_base_t base, int32_t id, void *data)
{
    (void)arg; (void)base;
    if (id == IP_EVENT_STA_GOT_IP) {
        ip_event_got_ip_t *e = (ip_event_got_ip_t *)data;
        g_st.got_ip = 1;
        g_st.root_ip_be = e->ip_info.ip.addr;
        hn_mesh_keep_default_netif();
    } else if (id == IP_EVENT_STA_LOST_IP) {
        g_st.got_ip = 0;
    }
}

#define CHECK(x) do { esp_err_t e_ = (x); if (e_ != ESP_OK) return (int32_t)e_; } while (0)

int32_t hn_mesh_start(const hn_mesh_cfg_t *c)
{
    if (c == NULL || c->channel < 1 || c->channel > 11 || c->max_layer < 1 || c->max_layer > 6) {
        return ESP_ERR_INVALID_ARG;
    }
    g_s1g_netif = netif_default; /* mmipal made its netif the default before we got here */
    g_st.is_root = c->is_root;

    esp_err_t nv = nvs_flash_init();
    if (nv == ESP_ERR_NVS_NO_FREE_PAGES || nv == ESP_ERR_NVS_NEW_VERSION_FOUND) {
        CHECK(nvs_flash_erase());
        nv = nvs_flash_init();
    }
    CHECK(nv);
    CHECK(esp_netif_init());
    esp_err_t el = esp_event_loop_create_default();
    if (el != ESP_OK && el != ESP_ERR_INVALID_STATE) {
        return (int32_t)el;
    }
    CHECK(esp_netif_create_default_wifi_mesh_netifs(&g_netif_sta, NULL));

    wifi_init_config_t wic = WIFI_INIT_CONFIG_DEFAULT();
    CHECK(esp_wifi_init(&wic));
    CHECK(esp_event_handler_register(IP_EVENT, ESP_EVENT_ANY_ID, &ip_event_handler, NULL));
    CHECK(esp_wifi_set_storage(WIFI_STORAGE_RAM));
    CHECK(esp_wifi_set_country_code("US", false));
    CHECK(esp_wifi_start());

    CHECK(esp_mesh_init());
    CHECK(esp_event_handler_register(MESH_EVENT, ESP_EVENT_ANY_ID, &mesh_event_handler, NULL));
    CHECK(esp_mesh_set_topology(MESH_TOPO_TREE));
    CHECK(esp_mesh_set_max_layer(c->max_layer));
    CHECK(esp_mesh_set_vote_percentage(1));
    CHECK(esp_mesh_set_xon_qsize(32));
    CHECK(esp_mesh_disable_ps());
    CHECK(esp_mesh_set_ap_assoc_expire(10));
    /* Fixed root: no election (esp_mesh.h esp_mesh_fix_root: every device in the network must
     * use the same setting). The designated root is typed MESH_ROOT. */
    CHECK(esp_mesh_fix_root(true));
    if (c->is_root) {
        CHECK(esp_mesh_set_type(MESH_ROOT));
    }

    mesh_cfg_t cfg = MESH_INIT_CONFIG_DEFAULT();
    memcpy((uint8_t *)&cfg.mesh_id, c->mesh_id, 6);
    cfg.channel = c->channel;
    cfg.allow_channel_switch = false;
    size_t sl = strlen(c->router_ssid);
    size_t pl = strlen(c->router_password);
    size_t al = strlen(c->ap_password);
    if (sl == 0 || sl > 32 || pl > 63 || al < 8 || al > 63) {
        return ESP_ERR_INVALID_ARG;
    }
    cfg.router.ssid_len = (uint8_t)sl;
    memcpy((uint8_t *)&cfg.router.ssid, c->router_ssid, sl);
    memcpy((uint8_t *)&cfg.router.password, c->router_password, pl);
    CHECK(esp_mesh_set_ap_authmode(WIFI_AUTH_WPA2_PSK));
    cfg.mesh_ap.max_connection = 4;
    cfg.mesh_ap.nonmesh_max_connection = 0;
    memcpy((uint8_t *)&cfg.mesh_ap.password, c->ap_password, al);
    CHECK(esp_mesh_set_config(&cfg));
    CHECK(esp_mesh_start());
    return 0;
}

void hn_mesh_status(hn_mesh_status_t *out)
{
    g_st.routing_table_size = g_st.started ? esp_mesh_get_routing_table_size() : 0;
    if (g_st.started && g_st.parent_connected) {
        wifi_ap_record_t ap;
        g_st.parent_rssi = (esp_wifi_sta_get_ap_info(&ap) == ESP_OK) ? ap.rssi : 0;
    }
    *out = g_st;
}

int32_t hn_resolve_ipv4(const char *name, uint32_t *ip_be)
{
    struct addrinfo hints;
    struct addrinfo *res = NULL;
    memset(&hints, 0, sizeof(hints));
    hints.ai_family = AF_INET;
    hints.ai_socktype = SOCK_DGRAM;
    if (lwip_getaddrinfo(name, NULL, &hints, &res) != 0 || res == NULL) {
        return -1;
    }
    int32_t r = -1;
    if (res->ai_family == AF_INET && res->ai_addr != NULL) {
        *ip_be = ((struct sockaddr_in *)res->ai_addr)->sin_addr.s_addr;
        r = 0;
    }
    lwip_freeaddrinfo(res);
    return r;
}

int32_t hn_mesh_send(uint32_t mode, const uint8_t *data, uint16_t len, const uint8_t mac[6], uint32_t ip_be, uint16_t port)
{
    mesh_data_t d = { .data = (uint8_t *)data, .size = len, .proto = MESH_PROTO_BIN, .tos = MESH_TOS_P2P };
    mesh_addr_t to;
    memset(&to, 0, sizeof(to));
    switch (mode) {
    case HN_MESH_TO_ROOT:
        return esp_mesh_send(NULL, &d, MESH_DATA_NONBLOCK, NULL, 0);
    case HN_MESH_TO_IP:
        to.mip.ip4.addr = ip_be;
        to.mip.port = port;
        return esp_mesh_send(&to, &d, MESH_DATA_TODS | MESH_DATA_NONBLOCK, NULL, 0);
    case HN_MESH_TO_MAC:
        memcpy(to.addr, mac, 6);
        return esp_mesh_send(&to, &d, MESH_DATA_P2P | MESH_DATA_NONBLOCK, NULL, 0);
    case HN_MESH_BROADCAST:
        memset(to.addr, 0xff, 6);
        return esp_mesh_send(&to, &d, MESH_DATA_P2P | MESH_DATA_NONBLOCK, NULL, 0);
    default:
        return ESP_ERR_INVALID_ARG;
    }
}

int32_t hn_mesh_recv(uint8_t *buf, uint16_t cap, uint32_t timeout_ms, uint8_t from_mac[6])
{
    mesh_addr_t from;
    mesh_data_t d = { .data = buf, .size = cap };
    int flag = 0;
    esp_err_t e = esp_mesh_recv(&from, &d, (int)timeout_ms, &flag, NULL, 0);
    if (e == ESP_ERR_MESH_TIMEOUT) {
        return 0;
    }
    if (e != ESP_OK) {
        return -(int32_t)(e & 0xffff) - 1;
    }
    memcpy(from_mac, from.addr, 6);
    return (int32_t)d.size;
}

int32_t hn_mesh_recv_tods(uint8_t *buf, uint16_t cap, uint32_t timeout_ms, uint8_t from_mac[6], uint32_t *to_ip_be, uint16_t *to_port)
{
    mesh_addr_t from, to;
    mesh_data_t d = { .data = buf, .size = cap };
    int flag = 0;
    esp_err_t e = esp_mesh_recv_toDS(&from, &to, &d, (int)timeout_ms, &flag, NULL, 0);
    if (e == ESP_ERR_MESH_TIMEOUT) {
        return 0;
    }
    if (e != ESP_OK) {
        return -(int32_t)(e & 0xffff) - 1;
    }
    memcpy(from_mac, from.addr, 6);
    *to_ip_be = to.mip.ip4.addr;
    *to_port = to.mip.port;
    return (int32_t)d.size;
}

/* ABI checks for the Rust mirrors in hn-platform/src/sys.rs (MeshCfg, MeshStatus). */
_Static_assert(sizeof(void *) == 4, "Rust mirrors assume a 32-bit target");
_Static_assert(offsetof(hn_mesh_cfg_t, mesh_id) == 12, "hn_mesh_cfg_t.mesh_id");
_Static_assert(offsetof(hn_mesh_cfg_t, channel) == 18, "hn_mesh_cfg_t.channel");
_Static_assert(offsetof(hn_mesh_cfg_t, max_layer) == 19, "hn_mesh_cfg_t.max_layer");
_Static_assert(offsetof(hn_mesh_cfg_t, is_root) == 20, "hn_mesh_cfg_t.is_root");
_Static_assert(sizeof(hn_mesh_cfg_t) == 24, "hn_mesh_cfg_t size");
_Static_assert(sizeof(hn_mesh_status_t) == 44, "hn_mesh_status_t size");
_Static_assert(offsetof(hn_mesh_status_t, root_ip_be) == 28, "hn_mesh_status_t.root_ip_be");
_Static_assert(MESH_MPS == 1472, "hn-mesh MESH_MPS");
_Static_assert(HN_MESH_TO_ROOT == 0 && HN_MESH_TO_IP == 1 && HN_MESH_TO_MAC == 2 && HN_MESH_BROADCAST == 3, "send modes");
_Static_assert(configTICK_RATE_HZ == 1000, "Rust queue waits assume a 1 ms tick");
