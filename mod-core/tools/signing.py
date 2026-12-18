# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
# Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
# built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
# The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
"""A release's list and its signature: SHA256SUMS, and Ed25519 over it (src/updater/upd_crypto.c checks both).

SHA256SUMS is "# <product id> <version>", then "<sha256>  <name>" per asset. SHA256SUMS.sig is the signature over
those bytes, base64url without padding: a product with a release key (src/product.h, NPLN_RELEASE_KEY) publishes it,
one without publishes the list alone. A key's private half is a 32-byte seed as base64url; its public half, as the
updater is built with it, is "kid:base64url".

Ed25519 is written here from RFC 8032 (section 6, the reference: plain and slow), so signing needs no package. It
does not run in constant time: sign on a PC that is yours.
"""
import base64
import hashlib
import pathlib
import sys

# ---- Ed25519 (RFC 8032, section 6)
P = 2**255 - 19
L = 2**252 + 27742317777372353535851937790883648493


def _inv(x):
    return pow(x, P - 2, P)


D = -121665 * _inv(121666) % P
I = pow(2, (P - 1) // 4, P)


def _add(a, b):
    A = (a[1] - a[0]) * (b[1] - b[0]) % P
    B = (a[1] + a[0]) * (b[1] + b[0]) % P
    C = 2 * a[3] * b[3] * D % P
    Dd = 2 * a[2] * b[2] % P
    E, F, G, H = B - A, Dd - C, Dd + C, B + A
    return (E * F % P, G * H % P, F * G % P, E * H % P)


def _mul(s, p):
    q = (0, 1, 1, 0)
    while s > 0:
        if s & 1:
            q = _add(q, p)
        p = _add(p, p)
        s >>= 1
    return q


def _x(y, sign):
    x2 = (y * y - 1) * _inv(D * y * y + 1) % P
    x = pow(x2, (P + 3) // 8, P)
    if (x * x - x2) % P:
        x = x * I % P
    return P - x if (x & 1) != sign else x


_GY = 4 * _inv(5) % P
_GX = _x(_GY, 0)
G = (_GX, _GY, 1, _GX * _GY % P)


def _compress(p):
    zi = _inv(p[2])
    x, y = p[0] * zi % P, p[1] * zi % P
    return (y | ((x & 1) << 255)).to_bytes(32, "little")


def _expand(seed):
    h = hashlib.sha512(seed).digest()
    a = int.from_bytes(h[:32], "little")
    a &= (1 << 254) - 8
    a |= 1 << 254
    return a, h[32:]


def public_key(seed):
    return _compress(_mul(_expand(seed)[0], G))


def sign(msg, seed):
    a, prefix = _expand(seed)
    pub = _compress(_mul(a, G))
    r = int.from_bytes(hashlib.sha512(prefix + msg).digest(), "little") % L
    rs = _compress(_mul(r, G))
    h = int.from_bytes(hashlib.sha512(rs + pub + msg).digest(), "little") % L
    return rs + ((r + h * a) % L).to_bytes(32, "little")


# ---- the key's files
def b64url(data):
    return base64.urlsafe_b64encode(data).decode().rstrip("=")


def key_entry(seed, kid):
    """The public key as the updater's list has keys: "kid:base64url"."""
    return f"{kid}:{b64url(public_key(seed))}"


def load_seed(path):
    text = pathlib.Path(path).read_text().strip()
    seed = base64.urlsafe_b64decode(text + "=" * (-len(text) % 4))
    if len(seed) != 32:
        sys.exit(f"{path} is not a release key (32 bytes as base64url)")
    return seed


# ---- the signed list
def write_sums(product, version, seed, assets, folder=None):
    """SHA256SUMS of product's release over the assets, in folder (default: the first asset's), and SHA256SUMS.sig,
    its signature by seed (None: a release that is not signed, the list alone). Returns the list's bytes."""
    assets = [pathlib.Path(a) for a in assets]
    folder = pathlib.Path(folder) if folder else assets[0].parent
    lines = [f"# {product} {version}"]
    for a in assets:
        lines.append(f"{hashlib.sha256(a.read_bytes()).hexdigest()}  {a.name}")
    sums = ("\n".join(lines) + "\n").encode()
    (folder / "SHA256SUMS").write_bytes(sums)
    if seed is not None:
        (folder / "SHA256SUMS.sig").write_bytes((b64url(sign(sums, seed)) + "\n").encode())
    return sums
