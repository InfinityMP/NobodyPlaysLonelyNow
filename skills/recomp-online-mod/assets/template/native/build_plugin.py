#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
# Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
# built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
"""Build the __NAME__ mod for __RUNTIME__ with zig cc.

    python native/build_plugin.py [--target windows|linux|all] [--package] [--install GAMEDIR] [--debug] [--zig PATH]
    python native/build_plugin.py --test

Writes native/build/mods/__MOD_ID__/ (the runtime's manifest, plugin/__MOD_ID__.dll|lib__MOD_ID__.so, i18n/, assets/,
hooks.txt, and the mod's updater) and, with --package, native/build/__MOD_ID__-mod-<VERSION>.zip, which extracts into
__RUNTIME__'s mods folder and is the asset the updater downloads. --install copies the mod folder into GAMEDIR/mods/.
--test builds and runs native/tests/test_plugin.c for this machine.

The game-independent modules are the NPLN mod core's (npln/mod-core, a git submodule: git submodule update --init),
compiled into the same library as __NAME__ (PRODUCT). Needs Zig 0.15.
Lines marked RUNTIME: are where this file meets __RUNTIME__'s mod API; fit them to it.
"""
import argparse
import json
import pathlib
import shutil
import subprocess
import sys
import zipfile

HERE = pathlib.Path(__file__).resolve().parent
ROOT = HERE.parent
SRC = HERE / "src"
BUILD = HERE / "build"
PACKAGE = HERE / "package"
CORE_DIR = ROOT / "npln" / "mod-core"
if not (CORE_DIR / "modcore.py").exists():
    sys.exit("npln/mod-core is not here: git submodule update --init")
sys.dont_write_bytecode = True
sys.path.insert(0, str(CORE_DIR))
import modcore  # noqa: E402

MOD_ID = "__MOD_ID__"
GAME_ID = "__GAME_ID__"          # at Beholder and the Identity Provider
MOD_NAME = "__NAME__"
MOD_REPO = "__REPO__"            # the updater's GitHub repo
RUNTIME_NAME = "__RUNTIME__"
ENV = "__ENV__"
PRODUCT = modcore.product_defines(id=MOD_ID, name=MOD_NAME, repo=MOD_REPO, env=ENV, runtime=RUNTIME_NAME, game=GAME_ID)

# The mod's own sources (native/src). Add each new file here.
SOURCES = ["plugin.c", "core_host.c", "i18n.c"]
# Linux: glibc 2.31, so the library also loads on older distributions and container runtimes.
TARGETS = {"windows": ("x86_64-windows-gnu", f"{MOD_ID}.dll"), "linux": ("x86_64-linux-gnu.2.31", f"lib{MOD_ID}.so")}
WARN = ["-Wall", "-Wextra", "-Werror", "-std=c11"]
INCLUDE = ["-I", str(SRC), "-I", str(modcore.SRC)]


def version():
    return (ROOT / "VERSION").read_text().strip()


def core_sources(target):
    plat, libs = modcore.PLAT[target]
    return [str(modcore.SRC / s) for s in modcore.SOURCES + plat], libs


def mod_dir():
    return BUILD / "mods" / MOD_ID


def run(cmd):
    print("+", " ".join(str(c) for c in cmd))
    subprocess.run([str(c) for c in cmd], check=True)


def build(zig, target, debug):
    triple, name = TARGETS[target]
    out_dir = mod_dir() / "plugin"
    out_dir.mkdir(parents=True, exist_ok=True)
    core, libs = core_sources(target)
    cmd = [zig, "cc", "-target", triple, "-shared", "-fvisibility=hidden", "-O0" if debug else "-O2", "-g" if debug else "-s",
           *WARN, *INCLUDE, *PRODUCT, f'-D{ENV}_VERSION="{version()}"', "-o", out_dir / name,
           *[SRC / s for s in SOURCES], *core]
    if target == "linux":
        cmd += ["-fPIC", "-D_GNU_SOURCE=", "-Wl,--no-undefined"]
    run(cmd + libs)
    for junk in list(out_dir.glob("*.lib")) + ([] if debug else list(out_dir.glob("*.pdb"))):
        junk.unlink()


def build_updater(zig, target):
    triple, ext, extra = modcore.UPDATER_TARGETS[target]
    out = mod_dir() / f"{MOD_ID}-updater{ext}"
    out.parent.mkdir(parents=True, exist_ok=True)
    run(modcore.updater_command(zig, out, triple, extra, PRODUCT))
    for junk in mod_dir().glob("*.pdb"):
        junk.unlink()
    if target == "linux":
        (mod_dir() / f"{MOD_ID}-updater.sh").write_bytes(modcore.UPDATER_SH.read_bytes().replace(b"\r\n", b"\n"))


def write_manifest():
    # RUNTIME: the manifest __RUNTIME__ reads. Fit it to the runtime's format (mod.json, mod.toml, ...).
    manifest = {"title": MOD_NAME, "version": version(), "has_plugin": True, "api": 1, "hooks": "hooks.txt"}
    (mod_dir() / "mod.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    hooks = HERE / "hooks.txt"
    if hooks.exists():
        shutil.copy2(hooks, mod_dir() / "hooks.txt")


def copy_package():
    for sub in ("i18n", "assets"):
        src = PACKAGE / sub
        if src.exists():
            shutil.copytree(src, mod_dir() / sub, dirs_exist_ok=True)
    shutil.copy2(ROOT / "CHANGELOG.md", mod_dir() / "CHANGELOG.md")


def package():
    zpath = BUILD / f"{MOD_ID}-mod-{version()}.zip"
    with zipfile.ZipFile(zpath, "w", zipfile.ZIP_DEFLATED) as z:
        for f in sorted(mod_dir().rglob("*")):
            if f.is_file():
                z.write(f, f.relative_to(BUILD / "mods").as_posix())
    print("packaged", zpath)
    return zpath


def test(zig):
    """The plugin's tests, for this machine: tests/test_plugin.c with the mod's sources and the mod core's."""
    target = "windows" if sys.platform == "win32" else "linux"
    plat, libs = modcore.PLAT[target]
    out = BUILD / "tests" / ("test_plugin.exe" if target == "windows" else "test_plugin")
    out.parent.mkdir(parents=True, exist_ok=True)
    tests = [HERE / "tests" / "test_plugin.c"]
    mine = [SRC / s for s in SOURCES if s != "plugin.c"]   # plugin.c needs the runtime: tests fake what it calls
    cmd = [zig, "cc", *WARN, *INCLUDE, *PRODUCT, f'-D{ENV}_VERSION="{version()}"', "-o", out, *tests, *mine,
           *[modcore.SRC / s for s in modcore.SOURCES + plat]]
    if target == "linux":
        cmd += ["-D_GNU_SOURCE=", "-lpthread", "-ldl"]
    run(cmd + libs)
    run([out])


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--target", choices=["windows", "linux", "all"], default="all")
    ap.add_argument("--package", action="store_true")
    ap.add_argument("--install", metavar="GAMEDIR")
    ap.add_argument("--debug", action="store_true")
    ap.add_argument("--test", action="store_true")
    ap.add_argument("--zig")
    a = ap.parse_args()
    zig = modcore.zig_path(a.zig)
    if a.test:
        test(zig)
        return
    if mod_dir().exists():
        shutil.rmtree(mod_dir())
    for t in (["windows", "linux"] if a.target == "all" else [a.target]):
        build(zig, t, a.debug)
        build_updater(zig, t)
    write_manifest()
    copy_package()
    if a.package:
        package()
    if a.install:
        dest = pathlib.Path(a.install) / "mods" / MOD_ID
        shutil.copytree(mod_dir(), dest, dirs_exist_ok=True)
        print("installed", dest)


if __name__ == "__main__":
    main()
