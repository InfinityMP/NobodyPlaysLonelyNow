#!/usr/bin/env python3
"""The mod's update from end to end, on this PC alone (modcore.py --test builds what it runs).

    test_updater.py --updater EXE --shipped EXE --game EXE --work DIR [--sh SCRIPT]

Nothing here reaches GitHub or any server but tests/fake_release.py's on 127.0.0.1, and nothing is signed by a
release key: the releases are signed with the tests' key (TEST_SEED), which only --updater accepts (a test build).
--shipped is built as a release's updater is: one release key (RELEASE_SEED here), no other.

The first part is the whole path a player takes. A fake game folder holds the mod at 0.1.0 and, where
the runtime is, tests/test_update_game.c: it asks the release list as the plugin does (online/update.c, with
<ENV>_UPDATE_API naming the fake host), finds 0.2.0 and installs it. The updater it starts downloads the three assets
from the same host, checks the signature and the hash, waits for the game to be gone, swaps the mod's files and
starts the game again, which now is 0.2.0 and finds nothing newer.

The rest runs the updater by itself: --rollback, and what it must refuse without touching a file (a package changed
after it was signed, another key's signature, the tests' key in a shipped build, an older version, a release host
over plain http that is not this PC, a game that still runs), then an install from a folder (--source).
"""
import argparse
import json
import pathlib
import shutil
import subprocess
import sys
import time
import zipfile

HERE = pathlib.Path(__file__).resolve().parent
sys.dont_write_bytecode = True
sys.path[:0] = [str(HERE), str(HERE.parent / "tools")]
import fake_release  # noqa: E402
import signing as sign  # noqa: E402

# the product the tests build as (src/product.h's defaults)
ID, NAME, REPO, ENV = "npln", "NPLN", "example/npln", "NPLN"
LIST_PATH = fake_release.list_path(REPO)

TEST_SEED = bytes(range(1, 33))        # signs the tests' releases; never a release's key
RELEASE_SEED = bytes(range(101, 133))  # stands for the release key in the tests' builds; signs nothing
OTHER_SEED = bytes(range(51, 83))      # a key no build accepts
WINDOWS = sys.platform == "win32"
EXT = ".exe" if WINDOWS else ""
UPDATER = ID + "-updater" + EXT
OLD, NEW = "0.1.0", "0.2.0"


def key_entry(which):
    return sign.key_entry(TEST_SEED, "test1") if which == "test" else sign.key_entry(RELEASE_SEED, "release1")


def mod_json(version):
    return (json.dumps({"id": ID, "name": NAME, "version": version}, indent=2) + "\n").encode()


def tree(folder):
    return {p.relative_to(folder).as_posix(): p.read_bytes() for p in sorted(folder.rglob("*")) if p.is_file()}


class Case:
    def __init__(self, args):
        self.args = args
        self.work = pathlib.Path(args.work)
        self.updater_bytes = pathlib.Path(args.updater).read_bytes()
        self.sh_bytes = pathlib.Path(args.sh).read_bytes().replace(b"\r\n", b"\n") if args.sh else None
        self.game = self.work / "Game"
        self.mod = self.game / "mods" / ID
        self.runtime = self.game / "recomp" / "build" / "full" / ("recomp_main_test" + EXT)
        self.env = dict(__import__("os").environ, **{ENV + "_UPDATER_QUIET": "1", ENV + "_DATA_DIR": str(self.work / "data")})
        self.env.pop(ENV + "_UPDATE_API", None)

    # ---- the fake install and the fake releases
    def old_files(self):
        files = {"mod.json": mod_json(OLD), "hooks.txt": b"# hooks of 0.1.0\n", "plugin/" + ID + (".dll" if WINDOWS else ".so"): b"library 0.1.0 " * 500,
                 "plugin/gone.dll": b"a library 0.2.0 no longer has", UPDATER: self.updater_bytes}
        if self.sh_bytes:
            files[ID + "-updater.sh"] = self.sh_bytes
        return files

    def new_files(self, version=NEW):
        files = {"mod.json": mod_json(version), "hooks.txt": f"# hooks of {version}\n".encode(),
                 "plugin/" + ID + (".dll" if WINDOWS else ".so"): f"library {version} ".encode() * 700,
                 "README.txt": b"new in this version\n", UPDATER: self.updater_bytes}
        if self.sh_bytes:
            files[ID + "-updater.sh"] = self.sh_bytes
        return files

    PLAYER = {ID + ".log": b"the player's log\n", "lobby-ca.pem": b"the player's CA\n", "beholder-cache.json": b"{}\n"}

    def install_old(self):
        if self.game.exists():
            shutil.rmtree(self.game)
        for name, data in {**self.old_files(), **self.PLAYER}.items():
            p = self.mod / name
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_bytes(data)
        if not WINDOWS:
            (self.mod / UPDATER).chmod(0o755)
        self.runtime.parent.mkdir(parents=True)
        shutil.copy2(self.args.game, self.runtime)
        (self.game / "lanceur.txt").write_text("where the launcher is\n")

    def release(self, name, version=NEW, seed=TEST_SEED, tamper=False):
        """A folder of releases (as tests/fake_release.py serves them) with one release in it."""
        folder = self.work / name / fake_release.tag_of(version)
        folder.mkdir(parents=True)
        zpath = folder / f"{ID}-mod-{version}.zip"
        with zipfile.ZipFile(zpath, "w") as z:
            for rel, data in self.new_files(version).items():
                info = zipfile.ZipInfo(ID + "/" + rel, date_time=(2026, 1, 1, 0, 0, 0))
                info.compress_type = zipfile.ZIP_DEFLATED
                info.create_system = 3
                info.external_attr = (0o100000 | (0o755 if "updater" in rel else 0o644)) << 16
                z.writestr(info, data)
        sign.write_sums(ID, version, seed, [zpath])
        if tamper:   # one byte of the package, after it was signed
            data = bytearray(zpath.read_bytes())
            data[len(data) // 2] ^= 1
            zpath.write_bytes(bytes(data))
        (folder / "notes.md").write_text("## What is new\n- the tests' release\n")
        return folder.parent

    # ---- running things
    def updater(self, *args, exe=None, api=None, expect=0):
        env = dict(self.env)
        if api:
            env[ENV + "_UPDATE_API"] = api
        cmd = [str(exe or self.mod / UPDATER), *args, "--quiet"]
        if exe:
            cmd += ["--mod-dir", str(self.mod)]
        r = subprocess.run(cmd, env=env, timeout=180, capture_output=True, text=True, errors="replace")
        if r.returncode != expect:
            print(r.stderr)
            raise AssertionError(f"{' '.join(cmd)}: exit {r.returncode}, expected {expect}")
        return r.stderr

    def result(self):
        text = (self.game / ("." + ID + "-update") / "result.txt").read_text()
        return dict(line.split("=", 1) for line in text.splitlines() if "=" in line)

    def wait_gone(self):
        """Until no fake game runs (the updater started one again): its program can be written to."""
        for _ in range(100):
            try:
                with open(self.runtime, "r+b"):
                    return
            except OSError:
                time.sleep(0.1)
        raise AssertionError("the fake game still runs")


def check(cond, what):
    if not cond:
        raise AssertionError(what)


def the_whole_path(c):
    good = c.release("good")
    server = fake_release.serve(good, REPO)
    api = f"http://127.0.0.1:{server.server_address[1]}"
    c.install_old()
    report = c.work / "report.txt"
    env = dict(c.env, **{ENV + "_UPDATE_API": api})
    r = subprocess.run([str(c.runtime), str(c.mod), str(report), "two words"], env=env, cwd=c.runtime.parent, timeout=120)
    check(r.returncode == 0, f"the fake game ended with {r.returncode}")
    lines = []
    for _ in range(600):   # the updater waits for the game, swaps, and starts it again: its second run reports
        lines = report.read_text().splitlines() if report.exists() else []
        if sum(line.startswith("run ") for line in lines) >= 2:
            break
        time.sleep(0.1)
    log = c.game / ("." + ID + "-update") / "updater.log"
    print("\n".join(lines))
    print(log.read_text() if log.exists() else "(no updater.log)")
    check(len(lines) == 4, "the game did not run twice")
    check(lines[0].startswith(f"run version={OLD} state=available latest={NEW} can_install=1 "), "0.2.0 was not offered")
    check(lines[1] == "install started=1 quit=1 state=started", "Install did not start the updater and ask to quit")
    check(lines[2] == f"closing version={OLD}", "a file was replaced while the game still ran")
    check(lines[3].startswith(f"run version={NEW} state=current ") and lines[3].endswith("args=[two words]"),
          "the game was not started again, as 0.2.0, with its arguments")
    c.wait_gone()
    res = c.result()
    check(res["code"] == "0" and res["version"] == NEW, f"result.txt: {res}")
    have = tree(c.mod)
    for name, data in c.new_files().items():
        check(have.get(name) == data, f"{name} is not 0.2.0's")
    check("plugin/gone.dll" not in have, "a library of 0.1.0 that 0.2.0 does not have stayed in plugin/")
    for name, data in c.PLAYER.items():
        check(have.get(name) == data, f"the player's {name} was touched")
    backup = tree(c.game / ("." + ID + "-update") / "backup" / "m")
    check(backup.get("mod.json") == mod_json(OLD) and "plugin/gone.dll" in backup, "the replaced files are not in the backup")
    want = [LIST_PATH] + [f"{LIST_PATH}/download/v{NEW}/{n}" for n in ("SHA256SUMS", "SHA256SUMS.sig", f"{ID}-mod-{NEW}.zip")]
    check(all(w in server.hits for w in want), f"asked of the fake host: {server.hits}")
    print(f"the whole path: {OLD} found {NEW} on {api}, the updater verified it, waited, swapped {len(c.new_files())} files, "
          f"and started the game again as {NEW}")

    # ---- --rollback: the files of 0.1.0 again
    c.updater("--rollback")
    have = tree(c.mod)
    check(have == {**c.old_files(), **c.PLAYER}, "--rollback did not put 0.1.0 back")
    print("--rollback: 0.1.0 is back, file for file")
    return server, api


def refusals(c, api):
    before = tree(c.mod)

    def unchanged(what):
        check(tree(c.mod) == before, f"{what}: the mod's files changed")
        print(f"refused, nothing changed: {what}")

    tampered = fake_release.serve(c.release("tampered", tamper=True), REPO)
    c.updater("--version", NEW, api=f"http://127.0.0.1:{tampered.server_address[1]}", expect=2)
    unchanged("a package changed after it was signed")
    tampered.shutdown()

    other = fake_release.serve(c.release("otherkey", seed=OTHER_SEED), REPO)
    c.updater("--version", NEW, api=f"http://127.0.0.1:{other.server_address[1]}", expect=2)
    unchanged("a release signed with another key")
    other.shutdown()

    c.updater("--version", NEW, exe=c.args.shipped, api=api, expect=2)
    unchanged("the tests' key, for an updater built as a release's")

    older = fake_release.serve(c.release("older", version="0.0.9"), REPO)
    c.updater("--version", "0.0.9", api=f"http://127.0.0.1:{older.server_address[1]}", expect=2)
    unchanged("a version older than the installed one")
    older.shutdown()

    c.updater("--version", NEW, api="http://192.0.2.1:9", expect=6)
    check("https" in c.result()["message"], "the refusal of a plain http host is not said")
    unchanged("a release host over plain http that is not this PC")

    game = subprocess.Popen([str(c.runtime), str(c.mod), str(c.work / "unused.txt"), "--stay", "60"])
    try:
        time.sleep(0.5)
        c.updater("--version", NEW, "--wait-seconds", "1", api=api, expect=3)
        unchanged("a game that still runs")
    finally:
        game.kill()
        game.wait()
    c.wait_gone()


def from_a_folder(c):
    c.updater("--version", NEW, "--source", str(c.work / "good" / f"v{NEW}"))
    have = tree(c.mod)
    check(all(have.get(n) == d for n, d in c.new_files().items()) and "plugin/gone.dll" not in have, "--source did not install 0.2.0")
    print("--source: 0.2.0 installed from a folder")


def main():
    ap = argparse.ArgumentParser()
    for name in ("--updater", "--shipped", "--game", "--work"):
        ap.add_argument(name, required=True)
    ap.add_argument("--sh")
    c = Case(ap.parse_args())
    server, api = the_whole_path(c)
    refusals(c, api)
    from_a_folder(c)
    server.shutdown()
    print("test_updater: OK")


if __name__ == "__main__":
    main()
