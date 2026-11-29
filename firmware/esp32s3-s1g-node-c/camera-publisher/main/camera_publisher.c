/*
 * camera-publisher: ESP32-S3 camera board + MM6108 module 802.11ah.
 *
 * Captures small JPEG frames, wraps each as a moq-subghz-wire object (sealed with
 * ChaCha20-Poly1305 when HN_SEAL), fragments it into <=255 B wire frames (XOR parity FEC) and
 * sends every frame as one UDP datagram to the relay over the normal 802.11ah STA link.
 * Original code; links the vendor SDK only through hn_common (its public API).
 */
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <arpa/inet.h>
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"
#include "esp_camera.h"
#include "esp_log.h"
#include "esp_system.h"
#include "hn_common.h"

static const char *TAG = "hn-cam";
#define ROLE "publisher"
#define MODE (HN_SEAL ? "sealed" : "plain")

/*
 * ESP32-S3 camera board camera pin map. Source: the board vendor wiki, "Camera Usage" for ESP32-S3 board
 * Sense ((vendor link removed) table "S3 GPIO / Camera":
 *   XMCLK GPIO10, DVP_PCLK GPIO13, DVP_VSYNC GPIO38, DVP_HREF GPIO47, CAM_SCL GPIO39, CAM_SDA GPIO40,
 *   DVP_Y2 GPIO15, Y3 GPIO17, Y4 GPIO18, Y5 GPIO16, Y6 GPIO14, Y7 GPIO12, Y8 GPIO11, Y9 GPIO48.
 * The the board vendor SDK example web_camera_serve uses the same numbers. esp32-camera names d0..d7 are
 * Y2..Y9. None of these overlap the 802.11ah SPI pins (1,2,3,4,5,7,8,9). PWDN and RESET are not wired.
 */
static esp_err_t init_camera(void)
{
    camera_config_t c = {
        .pin_pwdn = -1, .pin_reset = -1,
        .pin_xclk = 10,
        .pin_sccb_sda = 40, .pin_sccb_scl = 39,
        .pin_d0 = 15, .pin_d1 = 17, .pin_d2 = 18, .pin_d3 = 16,
        .pin_d4 = 14, .pin_d5 = 12, .pin_d6 = 11, .pin_d7 = 48,
        .pin_vsync = 38, .pin_href = 47, .pin_pclk = 13,
        .xclk_freq_hz = 20000000,
        .ledc_timer = LEDC_TIMER_0, .ledc_channel = LEDC_CHANNEL_0,
        .pixel_format = PIXFORMAT_JPEG,
#if defined(HN_FRAMESIZE_QQVGA)
        .frame_size = FRAMESIZE_QQVGA,
#elif defined(HN_FRAMESIZE_CIF)
        .frame_size = FRAMESIZE_CIF,
#elif defined(HN_FRAMESIZE_VGA)
        .frame_size = FRAMESIZE_VGA,
#else
        .frame_size = FRAMESIZE_QVGA,
#endif
        .jpeg_quality = HN_JPEG_QUALITY,
        .fb_count = 2,
        .fb_location = CAMERA_FB_IN_PSRAM,
        .grab_mode = CAMERA_GRAB_LATEST,
    };
    return esp_camera_init(&c);
}

struct tx_ctx {
    int sock;
    struct sockaddr_in relay;
    uint32_t frames, bytes, errs, in_burst;
};

static void send_frame_cb(const uint8_t *frame, size_t len, void *user)
{
    struct tx_ctx *t = user;
    if (sendto(t->sock, frame, len, 0, (struct sockaddr *)&t->relay, sizeof(t->relay)) < 0) {
        t->errs++;
    } else {
        t->frames++;
        t->bytes += (uint32_t)len;
    }
    if (++t->in_burst >= HN_BURST) { /* soft pacing so the 802.11ah driver queue is not flooded */
        t->in_burst = 0;
        vTaskDelay(1);
    }
}

void app_main(void)
{
    printf("\ns1g camera-publisher (core backend %s)\n", hn_backend());

    hn_net_up();

    esp_err_t err = init_camera();
    if (err != ESP_OK) {
        printf("camera init failed: 0x%x\n", err);
        return;
    }

    hn_config_t cfg;
    memset(&cfg, 0, sizeof(cfg));
    cfg.fec_k = HN_FEC_K;
    cfg.gop = HN_GOP;
#if HN_SEAL
    if (!hn_hex32(HN_KEY_HEX, cfg.key_out)) {
        printf("HN_KEY_HEX is not 64 hex chars\n");
        return;
    }
    cfg.has_key_out = 1;
    hn_random(cfg.salt_out, HN_SALT_LEN); /* fresh salt every boot, never reuse a nonce space */
#endif
    hn_node_t *node = hn_node_new(&cfg);
    if (!node) {
        printf("hn_node_new failed\n");
        return;
    }
    /* Full salt on every object: a relay that joins mid-group can open it. Legacy objects still open. */
    hn_node_carry_full_salt(node, 1);

    struct tx_ctx t = { .sock = hn_udp_socket(0, 100) };
    if (t.sock < 0) {
        printf("socket failed\n");
        return;
    }
    t.relay.sin_family = AF_INET;
    t.relay.sin_port = htons(HN_RELAY_PORT);
    if (inet_aton(HN_RELAY_IP, &t.relay.sin_addr) == 0) {
        printf("bad HN_RELAY_IP\n");
        return;
    }
    ESP_LOGI(TAG, "sending to %s:%d, %s, fec_k=%d gop=%d fps=%d", HN_RELAY_IP, HN_RELAY_PORT, MODE, HN_FEC_K, HN_GOP, HN_FPS);

    uint32_t objects = 0, unsent = 0, capfail = 0, jpeg_bytes = 0, seal_us_sum = 0, seal_us_max = 0;
    uint64_t next = hn_now_us(), last_rep = next;
    uint32_t last_bytes = 0;
    const uint64_t period_us = 1000000ULL / HN_FPS;
    /* Same thresholds as hn_core::publisher::LinkGuard. */
    int link_up = 1, misses = 0, attempt = 0;
    uint64_t down_us = 0;

    for (;;) {
        uint64_t now = hn_now_us();
        if (!link_up) {
            if (now - down_us >= 30000000ULL) {
                printf("link lost: reconnect failed after 30 s, restarting\n");
                esp_restart();
            }
            attempt++;
            {
                uint32_t shift = attempt > 4 ? 3 : (uint32_t)(attempt - 1);
                uint32_t wait_ms = 1000u << shift;
                printf("link lost: reconnecting (wait %u ms)\n", (unsigned)wait_ms);
                if (hn_net_reconnect(wait_ms)) {
                    printf("link up\n");
                    link_up = 1;
                    misses = 0;
                    attempt = 0;
                } else {
                    printf("link lost: reconnect failed\n");
                }
            }
        } else if (!hn_net_connected()) {
            printf("link lost\n");
            link_up = 0;
            down_us = now;
            attempt = 0;
            misses = 0;
        } else {
            camera_fb_t *fb = esp_camera_fb_get();
            uint64_t cap_us = hn_now_us();
            if (!fb || fb->format != PIXFORMAT_JPEG || fb->len == 0) {
                capfail++;
                if (fb) esp_camera_fb_return(fb);
            } else {
                /* seal + fragment + send all happen inside hn_publish; time the whole thing */
                uint64_t t0 = hn_now_us();
                uint32_t frames_before = t.frames;
                int n = hn_publish(node, cap_us, 0, fb->buf, fb->len, send_frame_cb, &t, NULL, NULL);
                uint32_t dt = (uint32_t)(hn_now_us() - t0);
                uint32_t frames_ok = t.frames - frames_before;
                if (n > 0 && frames_ok == (uint32_t)n) {
                    objects++;
                    jpeg_bytes += fb->len;
                    seal_us_sum += dt;
                    if (dt > seal_us_max) seal_us_max = dt;
                    misses = 0;
                } else {
                    unsent++;
                    if (n <= 0) printf("hn_publish failed: %d (jpeg %u B)\n", n, (unsigned)fb->len);
                    if (!hn_net_connected() || ++misses >= 3) {
                        printf("link lost\n");
                        link_up = 0;
                        down_us = hn_now_us();
                        attempt = 0;
                    }
                }
                esp_camera_fb_return(fb);
            }
            next += period_us;
            int64_t wait_us = (int64_t)next - (int64_t)hn_now_us();
            if (wait_us > 1000) {
                vTaskDelay(pdMS_TO_TICKS(wait_us / 1000));
            } else if (wait_us < -(int64_t)period_us * 4) {
                next = hn_now_us(); /* fell far behind: resync, do not burst */
            }
        }

        now = hn_now_us();
        if (now - last_rep >= (uint64_t)HN_REPORT_S * 1000000ULL) {
            uint64_t dt_us = now - last_rep;
            hn_stats_t st;
            hn_stats(node, &st);
            hn_line_relay(ROLE, MODE, "objects_sent", objects, "count");
            hn_line_relay(ROLE, MODE, "objects_unsent", unsent, "count");
            hn_line_relay(ROLE, MODE, "frames_sent", t.frames, "count");
            hn_line_relay(ROLE, MODE, "send_errors", t.errs, "count");
            hn_line_relay(ROLE, MODE, "capture_failures", capfail, "count");
            hn_line_relay(ROLE, MODE, "jpeg_avg_bytes", objects ? jpeg_bytes / objects : 0, "bytes");
            hn_line_relay(ROLE, MODE, "publish_us_avg", objects ? seal_us_sum / objects : 0, "us");
            hn_line_relay(ROLE, MODE, "publish_us_max", seal_us_max, "us");
            hn_line_link("tx_udp_bps", (long long)(t.bytes - last_bytes) * 8 * 1000000 / (long long)dt_us, "bps");
            hn_line_relay(ROLE, MODE, "heap_min_free_bytes", esp_get_minimum_free_heap_size(), "bytes"); /* benchmark suite */
            {
                int up = hn_net_connected();
                hn_line_link("link_state", up, "flag");
                hn_line_link("rssi_dbm", up ? hn_net_rssi() : 0, "dBm");
            }
            last_bytes = t.bytes;
            last_rep = now;
            (void)st;
        }
    }
}
