/*
 * subscriber: receives wire frames from the relay over UDP, reassembles objects (rebuilding one
 * lost frame per FEC block from parity), opens them when sealed, and counts objects, loss and
 * delay. Prints WS-RELAY v1 and WS-LINK v1 radio=s1g lines (formats in wsbench/src/lib.rs).
 *
 * Loss is counted from gaps in the publisher's frame_no, so it is end-to-end (publisher to here).
 * The clocks of the nodes are not synchronised, so delay is reported as latency_rel_min_us:
 * (rx time - capture time) minus the smallest such difference seen so far. It shows queueing
 * and jitter, not absolute one-way latency. There is no absolute latency number from this node.
 */
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <arpa/inet.h>
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"
#include <stdint.h>
#include "esp_system.h"
#include "hn_common.h"

#define ROLE "subscriber"
#if HN_SEAL
#define MODE "sealed"
#else
#define MODE "plain"
#endif

void app_main(void)
{
    printf("\ns1g subscriber (core backend %s)\n", hn_backend());
    hn_net_up();

    hn_config_t cfg;
    memset(&cfg, 0, sizeof(cfg));
#if HN_SEAL
    /* End to end: the publisher's key; the relay never sees it. */
    if (!hn_hex32(HN_KEY_HEX, cfg.key_in)) {
        printf("key is not 64 hex chars\n");
        return;
    }
    cfg.has_key_in = 1;
#endif
    hn_node_t *node = hn_node_new(&cfg);
    if (!node) { printf("hn_node_new failed\n"); return; }

    int sock = hn_udp_socket(HN_LISTEN_PORT, 100);
    if (sock < 0) { printf("bind failed\n"); return; }
    struct sockaddr_in relay = { .sin_family = AF_INET, .sin_port = htons(HN_RELAY_PORT) };
    if (inet_aton(HN_RELAY_IP, &relay.sin_addr) == 0) { printf("bad HN_RELAY_IP\n"); return; }
    printf("subscriber on udp/%d, relay %s:%d, %s\n", HN_LISTEN_PORT, HN_RELAY_IP, HN_RELAY_PORT, MODE);

    uint32_t objects = 0, lost = 0, jpeg_ok = 0, jpeg_bad = 0, recovered = 0, auth_fail = 0, bytes_rx = 0, bytes_last = 0;
    uint32_t expect = 0;
    bool have_expect = false;
    int64_t min_d = INT64_MAX;
    uint64_t lat_sum = 0, lat_max = 0, lat_n = 0;
    uint64_t last_rep = hn_now_us(), last_join = 0;
    uint8_t buf[512];

    for (;;) {
        uint64_t now = hn_now_us();
        if (objects == 0 && now - last_join >= 5000000ULL) { /* join until the first object: asks the relay to replay its cached group */
            sendto(sock, HN_JOIN_MAGIC, 4, 0, (struct sockaddr *)&relay, sizeof(relay));
            last_join = now;
        }
        int n = recvfrom(sock, buf, sizeof(buf), 0, NULL, NULL);
        if (n > 0) {
            bytes_rx += n;
            hn_object_t o;
            int r = hn_rx_push(node, buf, n, &o);
            if (r == HN_OBJECT) {
                uint64_t rx_us = hn_now_us();
                objects++;
                recovered += o.recovered;
                if (have_expect && o.frame_no > expect && o.frame_no - expect < 1000000) lost += o.frame_no - expect;
                if (!have_expect || o.frame_no >= expect) { expect = o.frame_no + 1; have_expect = true; }
                int64_t d = (int64_t)rx_us - (int64_t)o.cap_us;
                if (d < min_d) min_d = d;
                uint64_t rel = (uint64_t)(d - min_d);
                lat_sum += rel; lat_n++;
                if (rel > lat_max) lat_max = rel;
                if (o.au_len >= 4 && o.au[0] == 0xFF && o.au[1] == 0xD8 && o.au[o.au_len - 2] == 0xFF && o.au[o.au_len - 1] == 0xD9) jpeg_ok++;
                else jpeg_bad++;
            } else if (r == HN_ERR_AUTH) {
                auth_fail++;
            }
        }
        now = hn_now_us();
        if (now - last_rep >= (uint64_t)HN_REPORT_S * 1000000ULL) {
            hn_stats_t st;
            hn_stats(node, &st);
            long long dt = (long long)(now - last_rep);
            hn_line_relay(ROLE, MODE, "objects_ok", objects, "count");
            hn_line_relay(ROLE, MODE, "objects_lost", lost, "count");
            hn_line_relay(ROLE, MODE, "loss_permille", (objects + lost) ? (long long)lost * 1000 / (objects + lost) : 0, "permille");
            hn_line_relay(ROLE, MODE, "jpeg_ok", jpeg_ok, "count");
            hn_line_relay(ROLE, MODE, "jpeg_bad", jpeg_bad, "count");
            hn_line_relay(ROLE, MODE, "frames_recovered_by_fec", recovered, "count");
            hn_line_relay(ROLE, MODE, "auth_fail", auth_fail, "count");
            hn_line_relay(ROLE, MODE, "frames_bad", st.frames_bad, "count");
            hn_line_relay(ROLE, MODE, "dropped_incomplete", st.dropped_incomplete, "count");
            hn_line_relay(ROLE, MODE, "latency_rel_min_us_avg", lat_n ? lat_sum / lat_n : 0, "us");
            hn_line_relay(ROLE, MODE, "latency_rel_min_us_max", lat_max, "us");
            hn_line_link("rx_udp_bps", (long long)(bytes_rx - bytes_last) * 8 * 1000000 / dt, "bps");
            hn_line_relay(ROLE, MODE, "heap_min_free_bytes", esp_get_minimum_free_heap_size(), "bytes"); /* benchmark suite */
            hn_line_link("rssi_dbm", hn_net_rssi(), "dBm");
            bytes_last = bytes_rx;
            last_rep = now;
        }
    }
}
