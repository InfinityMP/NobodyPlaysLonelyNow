#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
# Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
# The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
"""The seat server's client in C: what a game's mod builds from it, and its test.

    python mod-core/modcore.py --test [--zig PATH]

As a module (a game's build script puts this folder on sys.path): SOURCES and PLAT are paths under SRC, with what they
link; product_defines() turns a product's names into the compiler's -D flags (src/product.h says what each is). The test
never reaches a real server: tests/fake_seat.py on 127.0.0.1, which a mod's own tests can use too.

Needs Zig 0.15 (--zig PATH, else zig on PATH, else ~/tools/zig-x86_64-windows-0.15.2/zig.exe).
"""
import argparse
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import time

HERE = pathlib.Path(__file__).resolve().parent
SRC = HERE / "src"
TESTS = HERE / "tests"
DEFAULT_ZIG = pathlib.Path.home() / "tools" / "zig-x86_64-windows-0.15.2" / "zig.exe"
WARN = ["-Wall", "-Wextra", "-Werror", "-std=c11"]

SOURCES = ["seatapi.c"]
# its system layer per target, with what it links (Windows: WinHTTP, DPAPI; Linux loads libcurl at run time). plat_secret
# is what a mod keeps a sign-in with: the client itself doesn't need it.
PLAT = {
    "windows": (["plat_win.c", "plat_http_win.c", "plat_secret_win.c"], ["-lws2_32", "-lwinhttp", "-lcrypt32"]),
    "linux": (["plat_posix.c", "plat_http_posix.c", "plat_secret_posix.c"], ["-lpthread", "-ldl"]),
}


def zig_path(arg=None):
    z = arg or shutil.which("zig") or str(DEFAULT_ZIG)
    if not pathlib.Path(z).exists() and not shutil.which(z):
        sys.exit(f"zig not found ({z}); pass --zig")
    return z


def host():
    return "windows" if sys.platform == "win32" else "linux"


def product_defines(id=None, game=None, app_key=None, default_server=None, retired_server=None):
    """The -D flags of a product (src/product.h); what is None keeps the header's default. retired_server: the official
    server's old addresses, lowercase, separated by ',', the oldest first (src/seatapi.h)."""
    names = {"NPLN_PRODUCT_ID": id, "NPLN_PRODUCT_GAME": game, "NPLN_PRODUCT_APP_KEY": app_key,
             "NPLN_DEFAULT_SERVER": default_server, "NPLN_RETIRED_SERVER": retired_server}
    out = []
    for macro, value in names.items():
        if value is not None:
            if '"' in value or "\\" in value:
                sys.exit(f"{macro}: {value!r} cannot be a C string here")
            out.append(f'-D{macro}="{value}"')
    return out


def wait_portfile(path, proc, what):
    for _ in range(400):
        if path.exists() and path.read_text():
            return
        if proc.poll() is not None:
            break
        time.sleep(0.05)
    raise RuntimeError(f"{what} did not start")


def run_test(zig, build):
    """tests/test_seatapi.c, built for the host into build/ and run against the fake seat server. Returns its exit code."""
    plat, libs = PLAT[host()]
    build.mkdir(parents=True, exist_ok=True)
    exe = build / ("test_seatapi" + (".exe" if host() == "windows" else ""))
    cmd = [zig, "cc", "-O1", "-g", *WARN, *product_defines(id="npln"), *(["-D_GNU_SOURCE="] if host() == "linux" else []),
           "-o", str(exe), str(TESTS / "test_seatapi.c"), *[str(SRC / s) for s in [*SOURCES, *plat]], *libs]
    print("+", " ".join(cmd), flush=True)
    if subprocess.run(cmd).returncode:
        return 1
    with tempfile.TemporaryDirectory() as tmp:
        portfile = pathlib.Path(tmp) / "port-seat"
        fake = subprocess.Popen([sys.executable, "-I", str(TESTS / "fake_seat.py"), str(portfile)])
        try:
            wait_portfile(portfile, fake, "tests/fake_seat.py")
            env = dict(os.environ, NO_PROXY="127.0.0.1,localhost", no_proxy="127.0.0.1,localhost", NPLN_NO_BROWSER="1")
            return subprocess.run([str(exe), str(portfile)], env=env).returncode
        finally:
            fake.kill()
            fake.wait()


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--zig")
    ap.add_argument("--test", action="store_true", help="build and run the test (into mod-core/build/)")
    args = ap.parse_args()
    if not args.test:
        ap.error("nothing to do: --test")
    sys.exit(1 if run_test(zig_path(args.zig), HERE / "build") else 0)


if __name__ == "__main__":
    main()
