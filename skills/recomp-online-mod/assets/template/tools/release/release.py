#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
# Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
# built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
"""The release's two files: native/build/release/<version>/__MOD_ID__-mod-<version>.zip and SHA256SUMS.

    python tools/release/release.py [--zig PATH] [--skip-tests]

SHA256SUMS's first line is "# __MOD_ID__ <version>"; the mod core's updater checks the zip against it.
.github/workflows/release.yml runs this for a tag.
"""
import argparse
import hashlib
import pathlib
import shutil
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
BUILD = ROOT / "native" / "build"


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--zig")
    ap.add_argument("--skip-tests", action="store_true")
    a = ap.parse_args()
    v = (ROOT / "VERSION").read_text().strip()
    zig = ["--zig", a.zig] if a.zig else []
    py = [sys.executable, "-X", "utf8", str(ROOT / "native" / "build_plugin.py")]
    if not a.skip_tests:
        subprocess.run(py + ["--test"] + zig, check=True)
    subprocess.run(py + ["--target", "all", "--package"] + zig, check=True)
    out = BUILD / "release" / v
    if out.exists():
        shutil.rmtree(out)
    out.mkdir(parents=True)
    name = f"__MOD_ID__-mod-{v}.zip"
    shutil.copy2(BUILD / name, out / name)
    digest = hashlib.sha256((out / name).read_bytes()).hexdigest()
    (out / "SHA256SUMS").write_text(f"# __MOD_ID__ {v}\n{digest}  {name}\n", encoding="utf-8", newline="\n")
    print("release files in", out)


if __name__ == "__main__":
    main()
