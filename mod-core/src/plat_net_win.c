// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// Adapted from MKWMP 7d3682a (native/probe/src/plat_net_win.c).
// plat_net.h on Windows (Winsock 2).
#include "plat_net.h"

#include <string.h>

void plat_net_init(void) {
    static volatile int32_t started;
    if (plat_load(&started)) return;
    WSADATA wsa;
    WSAStartup(MAKEWORD(2, 2), &wsa);   // reference-counted: a second caller racing here costs nothing
    plat_store(&started, 1);
}

int plat_dns_ipv4(const char *host, uint8_t ip[4]) {
    plat_net_init();
    struct addrinfo hints = {0}, *res = NULL;
    hints.ai_family = AF_INET;
    hints.ai_socktype = SOCK_STREAM;
    if (!host || !*host || getaddrinfo(host, NULL, &hints, &res) || !res) return 0;
    memcpy(ip, &((struct sockaddr_in *)res->ai_addr)->sin_addr, 4);
    freeaddrinfo(res);
    return 1;
}

void plat_sock_close(PlatSock s) { closesocket(s); }

int plat_sock_nonblock(PlatSock s) {
    u_long nb = 1;
    return ioctlsocket(s, FIONBIO, &nb);
}

void plat_sock_timeouts(PlatSock s, uint32_t ms) {
    DWORD tmo = ms;
    setsockopt(s, SOL_SOCKET, SO_RCVTIMEO, (const char *)&tmo, sizeof tmo);
    setsockopt(s, SOL_SOCKET, SO_SNDTIMEO, (const char *)&tmo, sizeof tmo);
}

void plat_sock_shutdown(PlatSock s) { shutdown(s, SD_BOTH); }

int plat_poll(PlatPollFd *fds, int n, int timeout_ms) { return WSAPoll(fds, (ULONG)n, timeout_ms); }

int plat_net_error(void) {
    switch (WSAGetLastError()) {
    case WSAEWOULDBLOCK: return PLAT_NET_WOULDBLOCK;
    case WSAEINPROGRESS: return PLAT_NET_INPROGRESS;
    case WSAEALREADY: return PLAT_NET_ALREADY;
    case WSAEISCONN: return PLAT_NET_ISCONN;
    case WSAEINTR: return PLAT_NET_INTR;
    case WSAECONNRESET: return PLAT_NET_CONNRESET;
    case WSAENOTSOCK:
    case WSAEFAULT:
    case WSAEINVAL:
    case WSANOTINITIALISED: return PLAT_NET_BROKEN;
    default: return PLAT_NET_OTHER;
    }
}

int plat_net_errno(void) { return WSAGetLastError(); }

enum { MAX_IOV = 1024 };

long plat_sock_sendv(PlatSock s, const PlatIov *v, int n) {
    WSABUF b[MAX_IOV];
    if (n < 0 || n > MAX_IOV) return -1;
    for (int i = 0; i < n; i++) b[i].buf = v[i].base, b[i].len = (ULONG)v[i].len;
    DWORD sent = 0;
    return WSASend(s, b, (DWORD)n, &sent, 0, NULL, NULL) ? -1 : (long)sent;
}

long plat_sock_recvv(PlatSock s, PlatIov *v, int n) {
    WSABUF b[MAX_IOV];
    if (n < 0 || n > MAX_IOV) return -1;
    for (int i = 0; i < n; i++) b[i].buf = v[i].base, b[i].len = (ULONG)v[i].len;
    DWORD got = 0, flags = 0;
    return WSARecv(s, b, (DWORD)n, &got, &flags, NULL, NULL) ? -1 : (long)got;
}
