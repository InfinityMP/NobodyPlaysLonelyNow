// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
// built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
// The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
// Adapted from MKWMP 7d3682a (native/probe/src/plat_net_posix.c).
// plat_net.h on Linux (and other POSIX systems).
#define _GNU_SOURCE
#include "plat_net.h"

#include <errno.h>
#include <fcntl.h>
#include <string.h>
#include <sys/time.h>
#include <sys/uio.h>
#include <unistd.h>

void plat_net_init(void) {}

#if !(defined(NPLN_BUILTIN) && defined(__FreeBSD__))   // the PS5's is plat_ps5.c's: the console's resolver
int plat_dns_ipv4(const char *host, uint8_t ip[4]) {
    struct addrinfo hints = {0}, *res = NULL;
    hints.ai_family = AF_INET;
    hints.ai_socktype = SOCK_STREAM;
    if (!host || !*host || getaddrinfo(host, NULL, &hints, &res) || !res) return 0;
    memcpy(ip, &((struct sockaddr_in *)res->ai_addr)->sin_addr, 4);
    freeaddrinfo(res);
    return 1;
}
#endif

void plat_sock_close(PlatSock s) { close(s); }

#if defined(NPLN_BUILTIN) && defined(__FreeBSD__)
#include <sys/ioctl.h>
// The built-in target's host: fcntl(F_SETFL) on a socket fails there with EACCES (13), which left every non-blocking
// connect (the HTTPS calls, the sign-in's token) failing. FIONBIO is the socket's own switch; SO_NBIO (0x1200) the system's.
int plat_sock_nonblock(PlatSock s) {
    int one = 1;
    if (!ioctl(s, FIONBIO, &one)) return 0;
    if (!setsockopt(s, SOL_SOCKET, 0x1200, &one, sizeof one)) return 0;
    int fl = fcntl(s, F_GETFL);
    return fl < 0 || fcntl(s, F_SETFL, fl | O_NONBLOCK) < 0;
}
#else
int plat_sock_nonblock(PlatSock s) {
    int fl = fcntl(s, F_GETFL);
    return fl < 0 || fcntl(s, F_SETFL, fl | O_NONBLOCK) < 0;
}
#endif

void plat_sock_timeouts(PlatSock s, uint32_t ms) {
    struct timeval tv = {(time_t)(ms / 1000u), (suseconds_t)(ms % 1000u) * 1000};
    setsockopt(s, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
    setsockopt(s, SOL_SOCKET, SO_SNDTIMEO, &tv, sizeof tv);
}

void plat_sock_shutdown(PlatSock s) { shutdown(s, SHUT_RDWR); }

int plat_poll(PlatPollFd *fds, int n, int timeout_ms) { return poll(fds, (nfds_t)n, timeout_ms); }

int plat_net_error(void) {
    switch (errno) {
    case EAGAIN:
#if EWOULDBLOCK != EAGAIN
    case EWOULDBLOCK:
#endif
        return PLAT_NET_WOULDBLOCK;
    case EINPROGRESS: return PLAT_NET_INPROGRESS;
    case EALREADY: return PLAT_NET_ALREADY;
    case EISCONN: return PLAT_NET_ISCONN;
    case EINTR: return PLAT_NET_INTR;
    case ECONNREFUSED:
    case ECONNRESET: return PLAT_NET_CONNRESET;
    case EBADF:
    case ENOTSOCK:
    case EFAULT:
    case EINVAL: return PLAT_NET_BROKEN;
    default: return PLAT_NET_OTHER;
    }
}

int plat_net_errno(void) { return errno; }

enum { MAX_IOV = 1024 };

static long msg(PlatSock s, PlatIov *v, int n, int reading) {
    struct iovec io[MAX_IOV];
    if (n < 0 || n > MAX_IOV) return -1;
    for (int i = 0; i < n; i++) io[i].iov_base = v[i].base, io[i].iov_len = v[i].len;
    struct msghdr m = {.msg_iov = io, .msg_iovlen = (size_t)n};
    ssize_t r = reading ? recvmsg(s, &m, 0) : sendmsg(s, &m, MSG_NOSIGNAL);
    return (long)r;
}

long plat_sock_sendv(PlatSock s, const PlatIov *v, int n) { return msg(s, (PlatIov *)v, n, 0); }
long plat_sock_recvv(PlatSock s, PlatIov *v, int n) { return msg(s, v, n, 1); }
