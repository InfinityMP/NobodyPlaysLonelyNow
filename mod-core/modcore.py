#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
# Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
# built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
# The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
"""The mod core: what a game's mod builds from it, and its tests.

    python mod-core/modcore.py --test [--zig PATH]

As a module (a game's build script puts this folder on sys.path): SOURCES, PLAT, UPDATER and the *_LIBS lists are
paths under SRC; product_defines() turns a product's names into the compiler's -D flags (src/product.h says what each
is); updater_command() is zig's command for the updater program; test_modules() and test_updater() build and run the
tests, which never reach a real server: fakes on 127.0.0.1 and files in a temporary folder.

Needs Zig 0.15 (--zig PATH, else zig on PATH, else ~/tools/zig-x86_64-windows-0.15.2/zig.exe).
"""
import argparse
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile

HERE = pathlib.Path(__file__).resolve().parent
SRC = HERE / "src"
TESTS = HERE / "tests"
I18N = HERE / "i18n"   # the shared catalog: <lang>.json, flat {key: text}, of the texts the core's own pages show
UPDATER_SH = HERE / "package" / "updater.sh"   # ships as <id>-updater.sh beside <id>-updater on Linux
DEFAULT_ZIG = pathlib.Path.home() / "tools" / "zig-x86_64-windows-0.15.2" / "zig.exe"
WARN = ["-Wall", "-Wextra", "-Werror", "-std=c11"]

# The modules a mod links: the online core, the server list, the providers, the account, friends and their news, a server's privacy
# policy, updates, the bug report, a
# JSON reader, the seat API, the zip writer and the updater's checks. The mod gives them npln_tr (src/online/update.c,
# src/online/bugreport.c): the text of a key in its catalogs, or the English one.
SOURCES = ["online/core.c", "online/servers.c", "online/providers.c", "online/account.c", "online/store.c", "online/signin.c", "infinity/inf_page.c", "infinity/inf.c", "infinity/inf_qr.c", "third_party/qrcodegen.c",
           "online/friends.c", "online/friendnews.c", "online/policy.c", "online/update.c", "online/bugreport.c", "online/nx_json.c", "seatapi.c", "zipw.c", "updater/upd_crypto.c", "updater/upd_semver.c",
           "updater/upd_zip.c"]
# their platform layer per target, with what it links (Windows: WinHTTP, Schannel, DPAPI; Linux loads libcurl and
# OpenSSL at run time)
PLAT = {
    "windows": (["plat_win.c", "plat_net_win.c", "plat_http_win.c", "plat_tls_win.c", "plat_tls_name.c", "plat_files_win.c",
                 "plat_secret_win.c"], ["-lws2_32", "-lwinhttp", "-lsecur32", "-lcrypt32"]),
    "linux": (["plat_posix.c", "plat_net_posix.c", "plat_http_posix.c", "plat_tls_posix.c", "plat_files_posix.c",
               "plat_secret_posix.c"], ["-lpthread", "-ldl"]),
}
# the updater, a program of its own in the mod's folder (src/updater/updater.c). Windows: of the window subsystem (no
# console flashes when the mod starts it). Linux: static, started by <id>-updater.sh.
UPDATER = ["updater/updater.c", "updater/upd_crypto.c", "updater/upd_zip.c", "updater/upd_semver.c"]
UPDATER_LIBS_WIN = ["-lwinhttp", "-lshell32", "-luser32", "-lgdi32", "-lntdll"]
UPDATER_TARGETS = {"windows": ("x86_64-windows-gnu", ".exe", ["-Wl,--subsystem,windows"] + UPDATER_LIBS_WIN),
                   "linux": ("x86_64-linux-musl", "", ["-static"])}
UPDATER_WARN = ["-Wall", "-Wextra", "-Werror"]   # GNU C

# the names the tests build under: src/product.h's defaults, and a network the bug form names
TEST_PRODUCT = {"id": "npln", "form_network": "Example Network"}


def zig_path(arg=None):
    z = arg or shutil.which("zig") or str(DEFAULT_ZIG)
    if not pathlib.Path(z).exists() and not shutil.which(z):
        sys.exit(f"zig not found ({z}); pass --zig")
    return z


def host():
    return "windows" if sys.platform == "win32" else "linux"


def product_defines(id=None, name=None, repo=None, env=None, runtime=None, runtime_key_prefix=None, form_network=None,
                    default_server=None, retired_server=None, release_key=None, game=None):
    """The -D flags of a product (src/product.h); what is None keeps the header's default. release_key is the public
    half of the key its releases are signed with ("kid:base64url"), for the mod and its updater alike: without one a
    release is the package and SHA256SUMS, with no signature. retired_server: the official server's old addresses,
    lowercase, separated by ',', the oldest first (src/seatapi.h)."""
    names = {"NPLN_PRODUCT_ID": id, "NPLN_PRODUCT_NAME": name, "NPLN_PRODUCT_REPO": repo, "NPLN_PRODUCT_ENV": env,
             "NPLN_RUNTIME_NAME": runtime, "NPLN_RUNTIME_KEY_PREFIX": runtime_key_prefix, "NPLN_FORM_NETWORK": form_network,
             "NPLN_DEFAULT_SERVER": default_server, "NPLN_RETIRED_SERVER": retired_server, "NPLN_RELEASE_KEY": release_key,
             "NPLN_PRODUCT_GAME": game}
    out = []
    for macro, value in names.items():
        if value is not None:
            if '"' in value or "\\" in value:
                sys.exit(f"{macro}: {value!r} cannot be a C string here")
            out.append(f'-D{macro}="{value}"')
    return out


def updater_command(zig, out, triple, extra, defines, release_key=None, test_key=None, testing=False):
    """zig's command for the updater: release_key is the key it accepts (None: the one in defines, product_defines'
    release_key; with neither, the product's releases are not signed and it asks for no signature), test_key a second
    one (a test or a dev build: UPDATER_TEST_KEY, which also lets a test fail a step and hide the window; testing
    gives a build without a key those two)."""
    cmd = [zig, "cc", *(["-target", triple] if triple else []), "-O2", "-s", *UPDATER_WARN, *defines]
    if release_key:
        cmd.append(f'-DUPDATER_RELEASE_KEY="{release_key}"')
    if test_key:
        cmd.append(f'-DUPDATER_TEST_KEY="{test_key}"')
    if testing:
        cmd.append("-DUPDATER_TESTING=1")
    return cmd + ["-o", str(out), *[str(SRC / s) for s in UPDATER], *extra]


def wait_portfile(path, proc, what):
    import time
    for _ in range(400):
        if path.exists() and path.read_text():
            return
        if proc.poll() is not None:
            break
        time.sleep(0.05)
    raise RuntimeError(f"{what} did not start")


def test_modules(zig, build):
    """The modules' tests (tests/test_*.c), built for the host into build/ and run. Returns the failures."""
    h = host()
    libs = PLAT[h][1]
    defines = product_defines(**TEST_PRODUCT)
    out_dir = pathlib.Path(build) / "test-modules"
    out_dir.mkdir(parents=True, exist_ok=True)
    ext = ".exe" if h == "windows" else ""
    sfx = "win" if h == "windows" else "posix"
    # name: the modules it tests, with the platform files they call
    suites = {
        "test_zipw": ["zipw.c", "updater/upd_zip.c"],
        "test_update": ["updater/upd_semver.c"],
        "test_bugreport": ["online/bugreport.c", "zipw.c", "updater/upd_zip.c", f"plat_{sfx}.c", f"plat_files_{sfx}.c",
                           f"plat_secret_{sfx}.c"],
        "test_servers": ["online/core.c", "online/servers.c", "seatapi.c", f"plat_{sfx}.c", f"plat_http_{sfx}.c"],
        "test_account": ["online/core.c", "online/servers.c", "online/providers.c", "online/account.c", "online/store.c", "online/signin.c",
                         "seatapi.c", f"plat_{sfx}.c", f"plat_http_{sfx}.c", f"plat_files_{sfx}.c", f"plat_secret_{sfx}.c"],
        "test_store": ["online/store.c", "seatapi.c", f"plat_{sfx}.c", f"plat_http_{sfx}.c", f"plat_files_{sfx}.c",
                       f"plat_secret_{sfx}.c"],
        "test_friendnews": ["online/friendnews.c"],
        "test_page": ["infinity/inf_page.c", "infinity/inf_qr.c", "third_party/qrcodegen.c"],
        "test_friends": ["online/core.c", "online/friends.c", "online/policy.c", "seatapi.c", f"plat_{sfx}.c",
                         f"plat_http_{sfx}.c"],
    }
    passed, failed = [], []
    for name, srcs in suites.items():
        exe = out_dir / (name + ext)
        cmd = [zig, "cc", "-O1", "-g", *WARN, *defines, *(["-D_GNU_SOURCE="] if h == "linux" else []), "-o", str(exe),
               str(TESTS / (name + ".c")), *[str(SRC / s) for s in srcs], *(libs if any("plat" in s for s in srcs) else [])]
        print("+", " ".join(cmd), flush=True)
        if subprocess.run(cmd).returncode:
            failed.append(name + " (build)")
            continue
        with tempfile.TemporaryDirectory() as tmp:
            env = dict(os.environ, NO_PROXY="127.0.0.1", no_proxy="127.0.0.1", TEMP=tmp, TMP=tmp, TMPDIR=tmp,
                       NPLN_DATA_DIR=str(pathlib.Path(tmp) / "env-data"))
            fakes = []
            try:
                args = [tmp]
                if name == "test_bugreport":
                    args = []   # it makes its own folder under TEMP
                if name == "test_servers":   # two fake beholders with their servers: 7 servers 150 ms apart (wide enough
                    # that a busy machine's jitter never swaps two of them), 60 at once
                    files = []
                    for tag, n, gap in (("a", 7, 150), ("b", 60, 0)):
                        pf = pathlib.Path(tmp) / f"ports-{tag}"
                        fakes.append(subprocess.Popen([sys.executable, "-I", str(TESTS / "fake_beholder.py"), str(pf), str(n),
                                                       str(gap)]))
                        files.append(pf)
                    for pf, proc in zip(files, fakes):
                        wait_portfile(pf, proc, "tests/fake_beholder.py")
                    work = pathlib.Path(tmp) / "work"
                    work.mkdir()
                    args = [str(files[0]), str(files[1]), str(work)]
                if name == "test_page":   # its pictures stay in the build folder, for a look
                    args = [str(out_dir)]
                if name == "test_store":   # a folder of its own: never the user's store
                    work = pathlib.Path(tmp) / "work"
                    work.mkdir()
                    args = [str(work)]
                if name == "test_account":   # a fake seat server
                    pf = pathlib.Path(tmp) / "port-seat"
                    fakes.append(subprocess.Popen([sys.executable, "-I", str(TESTS / "fake_seat.py"), str(pf)]))
                    wait_portfile(pf, fakes[0], "tests/fake_seat.py")
                    work = pathlib.Path(tmp) / "work"
                    work.mkdir()
                    args = [str(pf), str(work)]
                if name == "test_friends":   # a fake seat server of its own
                    pf = pathlib.Path(tmp) / "port-seat"
                    fakes.append(subprocess.Popen([sys.executable, "-I", str(TESTS / "fake_seat.py"), str(pf)]))
                    wait_portfile(pf, fakes[0], "tests/fake_seat.py")
                    args = [str(pf)]
                print("+", exe, *args, flush=True)
                code = subprocess.run([str(exe), *args], env=env).returncode
            except RuntimeError as e:
                print(f"{name}: {e}", flush=True)
                code = 1
            finally:
                for f in fakes:
                    f.kill()
                    f.wait()
        (passed if code == 0 else failed).append(name)
    print(f"test-modules: {len(passed)} passed ({', '.join(passed)}), {len(failed)} failed"
          f"{' (' + ', '.join(failed) + ')' if failed else ''}", flush=True)
    return len(failed)


def test_updater(zig, build):
    """An update from end to end, never GitHub (tests/test_updater.py): a fake release on 127.0.0.1 signed with the
    tests' key, a fake game that runs online/update.c (tests/test_update_game.c), and the updater as a test build
    (the tests' key added) and as it ships (a release key only); then the same for a product without a release key
    (a game and an updater built with none, a release without a signature). Returns the script's exit code."""
    sys.dont_write_bytecode = True
    sys.path.insert(0, str(TESTS))
    import test_updater as tu
    h = host()
    ext = ".exe" if h == "windows" else ""
    sfx = "win" if h == "windows" else "posix"
    defines = product_defines(**TEST_PRODUCT)
    out_dir = pathlib.Path(build) / "test-updater"
    out_dir.mkdir(parents=True, exist_ok=True)
    extra = UPDATER_LIBS_WIN if h == "windows" else []
    signed = product_defines(**TEST_PRODUCT, release_key=tu.key_entry("release"))   # a product with a release key
    built = {"updater": out_dir / ("updater-test" + ext), "shipped": out_dir / ("updater-shipped" + ext),
             "game": out_dir / ("update-game" + ext), "unsigned-updater": out_dir / ("updater-unsigned" + ext),
             "unsigned-game": out_dir / ("update-game-unsigned" + ext)}

    def game(out, product):
        return [zig, "cc", "-O1", "-g", *WARN, *product, *(["-D_GNU_SOURCE="] if h == "linux" else []), "-o", str(out),
                str(TESTS / "test_update_game.c"),
                *[str(SRC / s) for s in ["online/update.c", "online/core.c", "seatapi.c", "online/nx_json.c", "updater/upd_semver.c",
                                         f"plat_{sfx}.c", f"plat_http_{sfx}.c", f"plat_files_{sfx}.c", f"plat_secret_{sfx}.c"]],
                *PLAT[h][1]]
    # the key reaches the updater by the product's flags or by its own: one build of each
    cmds = [updater_command(zig, built["updater"], None, extra, signed, test_key=tu.key_entry("test")),
            updater_command(zig, built["shipped"], None, extra, defines, tu.key_entry("release")),
            game(built["game"], signed),
            updater_command(zig, built["unsigned-updater"], None, extra, defines, testing=True),
            game(built["unsigned-game"], defines)]
    for cmd in cmds:
        print("+", " ".join(cmd), flush=True)
        if subprocess.run(cmd).returncode:
            return 1
    with tempfile.TemporaryDirectory() as tmp:
        env = dict(os.environ, NO_PROXY="127.0.0.1", no_proxy="127.0.0.1", TEMP=tmp, TMP=tmp, TMPDIR=tmp)
        cmd = [sys.executable, "-I", str(TESTS / "test_updater.py"), "--updater", str(built["updater"]),
               "--shipped", str(built["shipped"]), "--game", str(built["game"]),
               "--unsigned-updater", str(built["unsigned-updater"]), "--unsigned-game", str(built["unsigned-game"]), "--work", tmp]
        if h == "linux":
            cmd += ["--sh", str(UPDATER_SH)]
        print("+", " ".join(cmd), flush=True)
        return subprocess.run(cmd, env=env).returncode


# ---- the shared catalog (i18n/<lang>.json): what the Account page (src/infinity/) shows, translated once for every mod. A
# mod merges these files into its own catalogs, under its own texts (the mod wins on a clash), in the runtime's spelling
# of the language. The texts are plain Unicode in logical order (NFC): a runtime that wants Arabic or Devanagari shaped
# ahead does it when it merges.
CATALOG_LANGS = ["en", "ja", "fr", "de", "it", "es", "nl", "pt", "pt-BR", "ru", "zh-Hans", "zh-Hant", "ko", "es-419", "ca",
                 "gl", "eu", "pl", "tr", "uk", "th", "vi", "id", "ar", "hi"]
CATALOG_SOURCES = ["infinity"]   # folders under src/ whose INF_TR("key", "English") texts the catalog holds
NEVER_TRANSLATED = ["PIN", "Discord", "Infinity"]   # names: where the English has one, every language keeps it


def catalog_texts():
    """{key: English} from the code: every INF_TR("key", "English") under CATALOG_SOURCES."""
    import re
    pat = re.compile(r'INF_TR\(\s*"([^"]+)"\s*,\s*"((?:[^"\\]|\\.)*)"\s*\)')
    texts = {}
    for folder in CATALOG_SOURCES:
        for f in sorted((SRC / folder).glob("*.c")):
            for key, en in pat.findall(f.read_text(encoding="utf-8")):
                en = en.encode("utf-8").decode("unicode_escape").encode("latin-1").decode("utf-8")
                if texts.get(key, en) != en:
                    raise SystemExit(f"catalog: {key} has two English texts in the code")
                texts[key] = en
    return texts


def check_catalog():
    """The catalog against the code: every language has every key and nothing else, each text non-empty, NFC, at most
    4095 bytes, with the English's printf conversions in the same order and its names untranslated; en.json is the
    code's English. Returns the problems (one line each)."""
    import json
    import re
    import unicodedata
    conv = re.compile(r"%[-+ #0]*\d*(?:\.\d+)?(?:l|ll|z)?[sdiuxXcfg%]")
    code = catalog_texts()
    problems = []
    for lang in CATALOG_LANGS:
        path = I18N / f"{lang}.json"
        if not path.exists():
            problems.append(f"{lang}: no {path.name}")
            continue
        table = json.loads(path.read_text(encoding="utf-8"))
        for key in sorted(set(code) - set(table)):
            problems.append(f"{lang}: {key} missing")
        for key in sorted(set(table) - set(code)):
            problems.append(f"{lang}: {key} is in no code")
        for key, text in table.items():
            if key not in code:
                continue
            en = code[key]
            if lang == "en" and text != en:
                problems.append(f"en: {key} differs from the code")
            if not text or len(text.encode("utf-8")) > 4095 or unicodedata.normalize("NFC", text) != text:
                problems.append(f"{lang}: {key} empty, too long or not NFC")
            if conv.findall(text) != conv.findall(en):
                problems.append(f"{lang}: {key} conversions {conv.findall(text)} differ from the English {conv.findall(en)}")
            for name in NEVER_TRANSLATED:
                if name in en and name not in text:
                    problems.append(f"{lang}: {key} lost the name {name}")
    return problems


def run_tests(zig, build):
    """Both, and the catalog: the failures."""
    os.environ["NPLN_NO_BROWSER"] = "1"   # plat_open_url opens nothing: a test never reaches the real browser
    problems = check_catalog()
    for line in problems:
        print(f"catalog: {line}", flush=True)
    print(f"catalog: {'OK' if not problems else f'{len(problems)} problem(s)'} ({len(CATALOG_LANGS)} languages)", flush=True)
    failures = test_modules(zig, build) + (1 if problems else 0)
    code = test_updater(zig, build)
    print(f"test_updater: {'OK' if code == 0 else f'failed ({code})'}", flush=True)
    return failures + (code != 0)


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--zig")
    ap.add_argument("--test", action="store_true", help="build and run the tests (into mod-core/build/)")
    args = ap.parse_args()
    if not args.test:
        ap.error("nothing to do: --test")
    sys.exit(1 if run_tests(zig_path(args.zig), HERE / "build") else 0)


if __name__ == "__main__":
    main()
