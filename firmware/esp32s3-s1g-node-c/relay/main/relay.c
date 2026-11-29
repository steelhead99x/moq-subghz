/*
 * relay: receives moq-subghz-wire frames over UDP from the camera publisher, keeps the current
 * group in a cache, and fans each frame out to the subscribers listed in the local config.
 *
 * Pass-through only, by owner decision: frames are forwarded byte for byte. The relay never
 * holds a key and never opens the payload, so it has zero crypto cost and sealing stays end to
 * end from the publisher to the subscribers. It does not link the Rust core except for the
 * frame header check (hn_frame_peek), which does not touch payload.
 *
 * A subscriber asks for a replay of the cached group by sending the 4 byte datagram "HNJ1".
 * Only addresses in HN_SUBSCRIBERS are served. Original code; no transmit beyond ordinary UDP.
 */
#include <stdio.h>
#include <string.h>
#include <stdlib.h>
#include <sys/socket.h>
#include <arpa/inet.h>
#include "esp_heap_caps.h"
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"
#include "esp_system.h"
#include "hn_common.h"

#define ROLE "relay"
#define CACHE_MAX 512 /* frames of the current group; 512 * 256 B = 128 KB in PSRAM */

#define MODE "passthrough"

struct cached { uint8_t len; uint8_t b[255]; };

static struct sockaddr_in g_subs[HN_MAX_ENDPOINTS];
static int g_nsubs;
/* Per subscriber: consecutive send failures, and hn_now_us before which another send is skipped.
 * Same numbers as hn_core::relay (200 ms, doubling, cap 5 s). */
static uint32_t g_fail[HN_MAX_ENDPOINTS];
static uint64_t g_skip_until[HN_MAX_ENDPOINTS];
static int g_sock;
static struct cached *g_cache;
static int g_cache_n;
static int g_cache_group = -1;
static struct {
    uint32_t frames_rx, frames_bad, frames_dropped_src, frames_fwd, send_errs, send_skipped, objects_started;
    uint32_t groups, joins, replays, cache_overflow;
    uint64_t fwd_us_sum;
    uint32_t fwd_us_max;
} S;

static void cache_add(const uint8_t *f, size_t len)
{
    hn_frame_info_t fi;
    if (!hn_frame_peek(f, len, &fi)) return;
    if ((int)fi.group != g_cache_group) { /* a new group starts: the cache holds only the current one */
        g_cache_group = fi.group;
        g_cache_n = 0;
        S.groups++;
    }
    if (g_cache_n >= CACHE_MAX) { S.cache_overflow++; return; }
    g_cache[g_cache_n].len = (uint8_t)len;
    memcpy(g_cache[g_cache_n].b, f, len);
    g_cache_n++;
}

/* 1 sent, 0 failed (backoff armed), -1 skipped because this subscriber is already in backoff. */
static int offer(int i, const uint8_t *f, size_t len)
{
    uint64_t now = hn_now_us();
    uint32_t n, shift;
    uint64_t wait;
    if (now < g_skip_until[i]) { S.send_skipped++; return -1; }
    if (sendto(g_sock, f, len, 0, (struct sockaddr *)&g_subs[i], sizeof(g_subs[i])) < 0) {
        S.send_errs++;
        n = ++g_fail[i];
        shift = n > 6 ? 5 : n - 1;
        wait = 200000ULL << shift;
        if (wait > 5000000ULL) wait = 5000000ULL;
        g_skip_until[i] = now + wait;
        return 0;
    }
    g_fail[i] = 0;
    return 1;
}

static void fan_out(const uint8_t *f, size_t len)
{
    for (int i = 0; i < g_nsubs; i++) {
        if (offer(i, f, len) == 1) S.frames_fwd++;
    }
}

static bool is_sub(const struct sockaddr_in *a, int *idx)
{
    for (int i = 0; i < g_nsubs; i++)
        if (g_subs[i].sin_addr.s_addr == a->sin_addr.s_addr) { if (idx) *idx = i; return true; }
    return false;
}

static void report(void)
{
    hn_line_relay(ROLE, MODE, "frames_rx", S.frames_rx, "count");
    hn_line_relay(ROLE, MODE, "frames_bad", S.frames_bad, "count");
    hn_line_relay(ROLE, MODE, "frames_dropped_src", S.frames_dropped_src, "count");
    hn_line_relay(ROLE, MODE, "frames_fwd", S.frames_fwd, "count");
    hn_line_relay(ROLE, MODE, "send_errors", S.send_errs, "count");
    hn_line_relay(ROLE, MODE, "send_skipped", S.send_skipped, "count");
    hn_line_relay(ROLE, MODE, "objects_started", S.objects_started, "count");
    hn_line_relay(ROLE, MODE, "groups", S.groups, "count");
    hn_line_relay(ROLE, MODE, "cache_frames", g_cache_n, "count");
    hn_line_relay(ROLE, MODE, "cache_overflow", S.cache_overflow, "count");
    hn_line_relay(ROLE, MODE, "joins", S.joins, "count");
    hn_line_relay(ROLE, MODE, "replayed_frames", S.replays, "count");
    /* benchmark-suite metrics, same names as the Rust relay (docs/s1g-benchmark-suite.md) */
    hn_line_relay(ROLE, MODE, "fwd_us_avg", S.frames_fwd ? (long long)(S.fwd_us_sum / (S.frames_rx ? S.frames_rx : 1)) : 0, "us");
    hn_line_relay(ROLE, MODE, "fwd_us_max", S.fwd_us_max, "us");
    hn_line_relay(ROLE, MODE, "heap_min_free_bytes", esp_get_minimum_free_heap_size(), "bytes");
    hn_line_link("rssi_dbm", hn_net_rssi(), "dBm");
}

void app_main(void)
{
    printf("\ns1g relay, mode %s (core backend %s)\n", MODE, hn_backend());

    g_nsubs = hn_parse_endpoints(HN_SUBSCRIBERS, g_subs, HN_MAX_ENDPOINTS);
    if (g_nsubs <= 0) {
        printf("HN_SUBSCRIBERS is empty or malformed\n");
        return;
    }
    g_cache = heap_caps_calloc(CACHE_MAX, sizeof(struct cached), MALLOC_CAP_SPIRAM);
    if (!g_cache) g_cache = calloc(CACHE_MAX / 8, sizeof(struct cached)); /* no PSRAM: tiny cache */
    if (!g_cache) { printf("no memory for cache\n"); return; }

    struct in_addr pub_ip = { 0 };
    bool filter_src = HN_PUBLISHER_IP[0] && inet_aton(HN_PUBLISHER_IP, &pub_ip);

    hn_net_up();

    g_sock = hn_udp_socket(HN_RELAY_PORT, 200);
    if (g_sock < 0) { printf("bind failed\n"); return; }

    printf("relay listening on udp/%d, %d subscriber(s), cache %d frames\n", HN_RELAY_PORT, g_nsubs, CACHE_MAX);

    uint8_t buf[512];
    uint64_t last_rep = hn_now_us();
    for (;;) {
        struct sockaddr_in from;
        socklen_t fl = sizeof(from);
        int n = recvfrom(g_sock, buf, sizeof(buf), 0, (struct sockaddr *)&from, &fl);
        if (n > 0) {
            int si;
            if (n == 4 && memcmp(buf, HN_JOIN_MAGIC, 4) == 0) {
                if (is_sub(&from, &si)) {
                    S.joins++;
                    /* replay to the address the subscriber asked from (its configured port) */
                    if (hn_now_us() < g_skip_until[si]) {
                        S.send_skipped++;
                    } else {
                        for (int i = 0; i < g_cache_n; i++) {
                            int r = offer(si, g_cache[i].b, g_cache[i].len);
                            if (r < 0) break;
                            S.replays++;
                            if ((i & 7) == 7) vTaskDelay(1);
                        }
                    }
                }
            } else if (filter_src && from.sin_addr.s_addr != pub_ip.s_addr) {
                S.frames_dropped_src++;
            } else {
                S.frames_rx++;
                uint64_t t0 = hn_now_us();
                hn_frame_info_t fi;
                if (!hn_frame_peek(buf, n, &fi)) {
                    S.frames_bad++;
                } else {
                    if (fi.idx == 0 && !fi.parity) S.objects_started++;
                    cache_add(buf, n);
                    fan_out(buf, n);
                    uint32_t dt = (uint32_t)(hn_now_us() - t0);
                    S.fwd_us_sum += dt;
                    if (dt > S.fwd_us_max) S.fwd_us_max = dt;
                }
            }
        }
        uint64_t now = hn_now_us();
        if (now - last_rep >= (uint64_t)HN_REPORT_S * 1000000ULL) {
            report();
            last_rep = now;
        }
    }
}
