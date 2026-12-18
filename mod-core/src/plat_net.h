// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// Adapted from MKWMP 7d3682a (native/probe/src/plat_net.h).
// Sockets for the platform-neutral core (plat.h's sibling; include this one instead of plat.h where sockets are used,
// since Winsock must come before windows.h).
//
// The BSD calls themselves (socket, connect, bind, send, recv, sendto, recvfrom, getsockname, setsockopt, getsockopt,
// getaddrinfo, inet_addr, inet_ntoa, htons...) exist on both systems and are used directly. What differs is here:
// startup, close, non-blocking mode, timeouts, poll, scatter/gather I/O, shutdown and the error codes.
#ifndef NPLN_PLAT_NET_H
#define NPLN_PLAT_NET_H

#ifdef _WIN32
#include <winsock2.h>
#include <ws2tcpip.h>
typedef SOCKET PlatSock;
#define PLAT_NO_SOCK INVALID_SOCKET
typedef int plat_socklen_t;
typedef WSAPOLLFD PlatPollFd;
#define PLAT_POLLIN POLLRDNORM
#define PLAT_POLLOUT POLLWRNORM
#else
#include <arpa/inet.h>
#include <netdb.h>
#include <netinet/in.h>
#include <poll.h>
#include <sys/socket.h>
typedef int PlatSock;
#define PLAT_NO_SOCK (-1)
typedef socklen_t plat_socklen_t;
typedef struct pollfd PlatPollFd;
#define PLAT_POLLIN POLLIN
#define PLAT_POLLOUT POLLOUT
#endif

#include "plat.h"

#include <stddef.h>

void plat_net_init(void);                              // once per process (WSAStartup); safe to call again
void plat_sock_close(PlatSock s);
int plat_sock_nonblock(PlatSock s);                    // 0 on success
void plat_sock_timeouts(PlatSock s, uint32_t ms);     // send and receive timeouts of a blocking socket
void plat_sock_shutdown(PlatSock s);                   // both directions
int plat_poll(PlatPollFd *fds, int n, int timeout_ms); // as poll / WSAPoll: ready count, 0 timeout, -1 error

// A host's IPv4 address (a dotted address is taken as it is): 1 when found. The mod's own lookups go through here, not
// getaddrinfo: in the PS5 title getaddrinfo is the platform library's, which refuses every name
// (ps5platform/libc.h ps5_getaddrinfo), so the console's resolver is asked instead (plat_ps5.c).
int plat_dns_ipv4(const char *host, uint8_t ip[4]);

// The last socket call's failure, by meaning (WSAGetLastError / errno)
enum {
    PLAT_NET_OTHER,
    PLAT_NET_WOULDBLOCK,   // WSAEWOULDBLOCK / EAGAIN / EWOULDBLOCK
    PLAT_NET_INPROGRESS,   // a non-blocking connect started
    PLAT_NET_ALREADY,      // ... and is still going
    PLAT_NET_ISCONN,       // ... and is done
    PLAT_NET_INTR,
    PLAT_NET_CONNRESET,    // UDP: an earlier datagram's ICMP port-unreachable (WSAECONNRESET / ECONNREFUSED)
    PLAT_NET_BROKEN,       // the call itself was wrong: not a socket, a closed one, a bad buffer or argument
};
int plat_net_error(void);
int plat_net_errno(void);   // the same failure's own number (WSAGetLastError / errno), for the log

// Scatter / gather on a connected socket (WSASend / WSARecv, sendmsg / recvmsg): bytes moved, or -1
typedef struct { void *base; size_t len; } PlatIov;
long plat_sock_sendv(PlatSock s, const PlatIov *v, int n);
long plat_sock_recvv(PlatSock s, PlatIov *v, int n);

#endif
