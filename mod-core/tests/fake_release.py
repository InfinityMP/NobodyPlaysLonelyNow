# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
# Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
# built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
# The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
"""A product's releases that are not on GitHub: a folder of them served on 127.0.0.1, as the mod and its updater ask
GitHub for them:

    GET /repos/<repo>/releases                         the release list (src/online/update.c)
    GET /repos/<repo>/releases/download/<tag>/<name>   an asset (src/updater/updater.c)

A folder of releases holds one folder per tag; its files are the assets, notes.md the release's text.
"""
import http.server
import json
import pathlib
import threading


def tag_of(version):
    return ("alpha-v" if "-rc." in version else "v") + version


def release_list(folder):
    """GitHub's list for a folder of releases: one folder per tag, its files the assets, notes.md the body."""
    out = []
    for d in sorted(p for p in pathlib.Path(folder).iterdir() if p.is_dir()):
        notes = d / "notes.md"
        out.append({"tag_name": d.name, "draft": False, "prerelease": d.name.startswith("alpha-"),
                    "body": notes.read_text(encoding="utf-8") if notes.exists() else "",
                    "assets": [{"name": f.name} for f in sorted(d.iterdir()) if f.is_file() and f.name != "notes.md"]})
    return out


def list_path(repo):
    return f"/repos/{repo}/releases"


def serve(folder, repo, port=0):
    """Starts the server on 127.0.0.1 (port 0: any) for the releases of repo ("owner/name"). Returns it:
    .server_address[1] is the port, .hits the paths asked for, .shutdown() ends it."""
    folder = pathlib.Path(folder)
    list_path = globals()["list_path"](repo)

    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def answer(self, status, data, kind):
            self.send_response(status)
            self.send_header("Content-Type", kind)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def do_GET(self):
            path = self.path.split("?")[0]
            self.server.hits.append(path)
            if path == list_path:
                return self.answer(200, json.dumps(release_list(folder)).encode(), "application/json")
            parts = path[len(list_path):].strip("/").split("/") if path.startswith(list_path + "/download/") else []
            if len(parts) == 3 and all(p not in ("", ".", "..") and "\\" not in p for p in parts):
                f = folder / parts[1] / parts[2]
                if f.is_file() and f.name != "notes.md":
                    return self.answer(200, f.read_bytes(), "application/octet-stream")
            self.answer(404, b'{"message": "Not Found"}', "application/json")

    server = http.server.ThreadingHTTPServer(("127.0.0.1", port), Handler)
    server.hits = []
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server
