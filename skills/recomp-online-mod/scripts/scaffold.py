#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
# Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
"""Make a new InfinityMP mod repo from assets/template, with the product's names filled in.

    python scaffold.py --out ../ExampleMP --name ExampleMP --mod-id examplemp --game-id examplemp \
        --runtime ExampleRecomp --repo InfinityMP/ExampleMP --env EXMP --server-env EXAMPLEMP --ticket exmp1

Refuses to write into a folder that has files. Copies NobodyPlaysLonelyNow's LICENSE (AGPL-3.0-or-later). Then:
git init, git submodule add https://github.com/InfinityMP/NobodyPlaysLonelyNow.git npln, and the first build.
"""
import argparse
import pathlib
import re
import shutil
import sys

HERE = pathlib.Path(__file__).resolve().parent
TEMPLATE = HERE.parent / "assets" / "template"
NPLN_ROOT = HERE.parents[2]
RENAMES = {"gitignore": ".gitignore"}   # kept without the dot in the skill so it doesn't act on the NPLN repo
C_MACROS = {"__FILE__", "__LINE__", "__func__", "__VA_ARGS__", "__DATE__", "__TIME__"}   # not template tokens


def check(a):
    rules = [
        ("mod-id", a.mod_id, r"[a-z0-9]{1,24}"),
        ("game-id", a.game_id, r"[a-z0-9]{1,24}"),   # Beholder: no hyphen
        ("env", a.env, r"[A-Z][A-Z0-9]{1,11}"),
        ("server-env", a.server_env, r"[A-Z][A-Z0-9_]{1,23}"),
        ("ticket", a.ticket, r"[a-z][a-z0-9]{1,7}"),
        ("repo", a.repo, r"[A-Za-z0-9-]+/[A-Za-z0-9._-]+"),
        ("name", a.name, r"[A-Za-z0-9][A-Za-z0-9 ._-]{0,47}"),
    ]
    bad = [f"--{n} {v!r} does not match {p}" for n, v, p in rules if not re.fullmatch(p, v)]
    if bad:
        sys.exit("\n".join(bad))


def protocol():
    """The commit of npln-protocol that NobodyPlaysLonelyNow's own crates take: a mod's have to be the same."""
    revs = set(re.findall(r'anarqz/npln-protocol", rev = "([0-9a-f]{40})"', (NPLN_ROOT / "rust" / "Cargo.toml").read_text(encoding="utf-8")))
    if len(revs) != 1:
        sys.exit(f"rust/Cargo.toml names {len(revs)} commits of npln-protocol, not one")
    return revs.pop()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", required=True)
    ap.add_argument("--name", required=True, help="product name, e.g. ExampleMP")
    ap.add_argument("--mod-id", required=True)
    ap.add_argument("--game-id", help="Beholder and Identity Provider id (default: the mod id)")
    ap.add_argument("--runtime", required=True, help="the recomp's name, e.g. ExampleRecomp")
    ap.add_argument("--repo", required=True, help="GitHub owner/name of the mod repo")
    ap.add_argument("--env", required=True, help="the mod's dev-option prefix, e.g. EXMP")
    ap.add_argument("--server-env", help="the server's environment prefix (default: the mod id in capitals)")
    ap.add_argument("--ticket", required=True, help="seat ticket prefix, e.g. rcmp1")
    a = ap.parse_args()
    a.game_id = a.game_id or a.mod_id
    a.server_env = a.server_env or a.mod_id.upper()
    check(a)

    tokens = {
        "__NAME__": a.name, "__MOD_ID__": a.mod_id, "__GAME_ID__": a.game_id, "__RUNTIME__": a.runtime,
        "__NPLN_PROTOCOL__": protocol(), "__REPO__": a.repo, "__SERVER_ENV__": a.server_env, "__ENV__": a.env, "__TICKET__": a.ticket,
    }
    out = pathlib.Path(a.out).resolve()
    if out.exists() and any(out.iterdir()):
        sys.exit(f"{out} is not empty")
    for src in sorted(TEMPLATE.rglob("*")):
        if not src.is_file():
            continue
        rel = src.relative_to(TEMPLATE)
        rel = rel.with_name(RENAMES.get(rel.name, rel.name))
        dest = out / rel
        dest.parent.mkdir(parents=True, exist_ok=True)
        text = src.read_text(encoding="utf-8")
        for k, v in tokens.items():
            text = text.replace(k, v)
        left = set(re.findall(r"__[A-Z][A-Z_]*__", text)) - C_MACROS
        if left:
            sys.exit(f"{rel}: unknown template tokens {sorted(set(left))}")
        dest.write_text(text, encoding="utf-8", newline="\n")
    shutil.copy2(NPLN_ROOT / "LICENSE", out / "LICENSE")
    print(f"wrote {out}")
    print("next: git init; git submodule add https://github.com/InfinityMP/NobodyPlaysLonelyNow.git npln;"
          " cargo build --manifest-path rust/Cargo.toml; python native/build_plugin.py --target all")


if __name__ == "__main__":
    main()
