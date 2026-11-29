/*
 * Compile-time ABI checks for the Rust mirrors in hn-platform/src/sys.rs (sockaddr_in, timeval,
 * the socket constants, the FreeRTOS tick rate). No code is generated: if ESP-IDF changes a layout
 * or constant, the build fails here instead of the sockets misbehaving.
 */
#include <stddef.h>
#include <stdint.h>
#include "lwip/sockets.h"
#include "sys/time.h"
#include "freertos/FreeRTOS.h"
#include "hn_s1g_link.h"

_Static_assert(sizeof(struct sockaddr_in) == 16, "sockaddr_in size");
_Static_assert(offsetof(struct sockaddr_in, sin_len) == 0, "sin_len");
_Static_assert(offsetof(struct sockaddr_in, sin_family) == 1, "sin_family");
_Static_assert(offsetof(struct sockaddr_in, sin_port) == 2, "sin_port");
_Static_assert(offsetof(struct sockaddr_in, sin_addr) == 4, "sin_addr");
_Static_assert(offsetof(struct sockaddr_in, sin_zero) == 8, "sin_zero");
_Static_assert(sizeof(struct in_addr) == 4, "in_addr");
_Static_assert(AF_INET == 2, "AF_INET");
_Static_assert(SOCK_DGRAM == 2, "SOCK_DGRAM");
_Static_assert(IPPROTO_UDP == 17, "IPPROTO_UDP");
_Static_assert(SOL_SOCKET == 0xfff, "SOL_SOCKET");
_Static_assert(SO_RCVTIMEO == 0x1006, "SO_RCVTIMEO");
_Static_assert(sizeof(struct timeval) == 16, "timeval size (64-bit time_t)");
_Static_assert(offsetof(struct timeval, tv_usec) == 8, "tv_usec offset");
_Static_assert(sizeof(((struct timeval *)0)->tv_usec) == 4, "tv_usec width");
_Static_assert(sizeof(ssize_t) == sizeof(int), "ssize_t is int (Rust uses isize on a 32-bit target)");
_Static_assert(configTICK_RATE_HZ == 1000, "Rust delay_ms assumes a 1 ms tick");
/* hn-platform LinkCfg: 3 pointers + 2 ints + 2 more pointers in this order. */
_Static_assert(sizeof(hn_link_cfg_t) == 7 * sizeof(void *), "hn_link_cfg_t size");
_Static_assert(offsetof(hn_link_cfg_t, security) == 2 * sizeof(void *), "hn_link_cfg_t.security");
_Static_assert(offsetof(hn_link_cfg_t, ip) == 4 * sizeof(void *), "hn_link_cfg_t.ip");
_Static_assert(HN_SEC_OPEN == 0 && HN_SEC_OWE == 1 && HN_SEC_SAE == 2, "security numbering");
