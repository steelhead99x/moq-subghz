#include <string.h>
#include <stdlib.h>
#include <arpa/inet.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <unistd.h>
#include "esp_random.h"
#include "esp_timer.h"
#include "hn_common.h"

static int hexval(char c)
{
    if (c >= '0' && c <= '9') return c - '0';
    if (c >= 'a' && c <= 'f') return c - 'a' + 10;
    if (c >= 'A' && c <= 'F') return c - 'A' + 10;
    return -1;
}

bool hn_hex32(const char *hex, uint8_t out[32])
{
    if (strlen(hex) != 64) return false;
    for (int i = 0; i < 32; i++) {
        int a = hexval(hex[2 * i]), b = hexval(hex[2 * i + 1]);
        if (a < 0 || b < 0) return false;
        out[i] = (uint8_t)(a << 4 | b);
    }
    return true;
}

int hn_parse_endpoints(const char *s, struct sockaddr_in *out, int max)
{
    int n = 0;
    char tmp[16 * HN_MAX_ENDPOINTS + 8];
    if (strlen(s) >= sizeof(tmp)) return -1;
    strcpy(tmp, s);
    for (char *save = NULL, *tok = strtok_r(tmp, ", ", &save); tok; tok = strtok_r(NULL, ", ", &save)) {
        char *colon = strchr(tok, ':');
        if (!colon || n >= max) return -1;
        *colon = 0;
        long port = strtol(colon + 1, NULL, 10);
        memset(&out[n], 0, sizeof(out[n]));
        out[n].sin_family = AF_INET;
        out[n].sin_port = htons((uint16_t)port);
        if (port <= 0 || port > 65535 || inet_aton(tok, &out[n].sin_addr) == 0) return -1;
        n++;
    }
    return n;
}

int hn_udp_socket(uint16_t port, int rx_timeout_ms)
{
    int s = socket(AF_INET, SOCK_DGRAM, IPPROTO_UDP);
    if (s < 0) return -1;
    if (port) {
        struct sockaddr_in a = { .sin_family = AF_INET, .sin_port = htons(port) };
        a.sin_addr.s_addr = htonl(INADDR_ANY);
        if (bind(s, (struct sockaddr *)&a, sizeof(a)) < 0) {
            close(s);
            return -1;
        }
    }
    struct timeval tv = { .tv_sec = rx_timeout_ms / 1000, .tv_usec = (rx_timeout_ms % 1000) * 1000 };
    setsockopt(s, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof(tv));
    return s;
}

void hn_random(uint8_t *buf, size_t len)
{
    esp_fill_random(buf, len);
}

uint64_t hn_now_us(void)
{
    return (uint64_t)esp_timer_get_time();
}

void hn_line_link(const char *metric, long long value, const char *unit)
{
    printf("WS-LINK v1 radio=s1g metric=%s value=%lld unit=%s\n", metric, value, unit);
}

void hn_line_relay(const char *role, const char *mode, const char *metric, long long value, const char *unit)
{
    printf("WS-RELAY v1 role=%s mode=%s metric=%s value=%lld unit=%s\n", role, mode, metric, value, unit);
}
