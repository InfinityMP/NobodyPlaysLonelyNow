# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
# Free software under the GNU AGPL v3 or later (LICENSE) with the additional terms in ADDITIONAL-TERMS.md: a product
# built on this file must show "Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow".
# The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
# Adapted from MKWMP 7d3682a (native/probe/tests/fake_beholder.py).
"""A fake beholder and fake servers of a product for the mod's server list
(src/online/servers.c), over plain HTTP on 127.0.0.1. Used by build_plugin.py --test-ui (tests/test_servers.c).

    python fake_beholder.py PORTFILE N GAP_MS

N servers S1..SN, each on its own port, each answering GET /ping (204) after (i-1) * GAP_MS ms (reversed by
/ctl/reverse), GET /seat/v1/status (a server's status), and the beholder's listing of them on its own port. Four more
servers on the side, listed only after /ctl/extras?on=1: "plain" (answers 200 with a web page: not a server of the product),
"old" (a status without lobbyEndpoint), "noping" (a server of the product before /ping: 404, so the status is timed) and "gone"
(a port nobody listens on). The port file gets one "name port" line per server once everything listens: beholder,
s1..sN, plain, old, noping, gone.

Control, on the beholder's port (all answer 200 "ok"):
    /ctl/log             the requests since the last clear, one "port path" per line (the listing included)
    /ctl/clear           forget them
    /ctl/mode?m=ok|503|junk|big   what the listing answers: the list, a 503, a body that is not a list, 70 KB of it
    /ctl/extras?on=1|0   list the four extra servers too
    /ctl/reverse?on=1|0  the latency order of the servers turned around (S1 farthest)
    /ctl/v1only?on=1|0   an older beholder: /v2/<id>/listings answers 404, only /beholder/v1/servers lists

The listing is served both ways: GET /v2/<id>/listings (v2: players, meta.queued) and GET /beholder/v1/servers (v1).

Not the real servers (rust/seat, rust/beholder): only what the mod's client asks for.
"""
import json
import socket
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlparse

LOCK = threading.Lock()
LOG = []
STATE = {"mode": "ok", "extras": False, "reverse": False, "v1only": False}
N = 0
GAP = 0.0
PORTS = {}


def note(port, path):
    with LOCK:
        LOG.append(f"{port} {path}")


def status_body(index, lobby=True):
    body = {"name": f"fake-{index}", "seatsTotal": 32, "seated": index, "queued": 0,
            "privacy": {"version": "abc", "enforced": False}}
    if lobby:
        body["lobbyEndpoint"] = "lobby.test:8905"
    return body


def make_server_handler(kind, index):
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def answer(self, status, body=None, ctype="application/json"):
            data = b"" if body is None else (body if isinstance(body, bytes) else json.dumps(body).encode())
            self.send_response(status)
            if status != 204:
                self.send_header("Content-Type", ctype)
                self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            if status != 204:
                self.wfile.write(data)

        def do_GET(self):
            path = urlparse(self.path).path
            note(self.server.server_port, path)
            if kind == "plain":
                return self.answer(200, b"<html><body>hello</body></html>", "text/html")
            if path == "/ping":
                if kind == "noping":
                    return self.answer(404, {"error": {"code": "NOT_FOUND"}})
                delay = ((N - index) if STATE["reverse"] else (index - 1)) * GAP if kind == "server" else 0
                time.sleep(delay)
                return self.answer(204)
            if path == "/seat/v1/status":
                if kind == "noping":
                    time.sleep(0.01)
                return self.answer(200, status_body(index, lobby=kind != "old"))
            return self.answer(404, {"error": {"code": "NOT_FOUND"}})

    return Handler


class Beholder(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def reply(self, status, data, ctype="text/plain"):
        data = data if isinstance(data, bytes) else data.encode()
        self.send_response(status)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def listing(self, v2):
        def item(key, name, endpoint, **more):
            body = {"publicKey": key, "name": name, "endpoint": endpoint, "capacity": 32, **more}
            if v2:
                body.update({"id": key, "players": 0, "meta": {"queued": 0}})
            else:
                body.update({"seated": 0, "queued": 0})
            return body
        items = []
        for i in range(1, N + 1):
            items.append(item(f"key-{i}", f"S{i}", f"http://127.0.0.1:{PORTS[f's{i}']}", region="test", version="1.4.0",
                              firstSeen="2026-11-20T14:00:00Z", lastSeen="2026-11-29T10:00:00Z"))
        if STATE["extras"]:
            for name in ("plain", "old", "noping", "gone"):
                items.append(item(f"key-{name}", name.title(), f"http://127.0.0.1:{PORTS[name]}"))
        return {"game": "npln", "kind": "server", "items": items} if v2 else {"items": items}

    def do_GET(self):
        url = urlparse(self.path)
        query = parse_qs(url.query)
        if url.path in ("/beholder/v1/servers", "/v2/npln/listings"):
            note(self.server.server_port, url.path)
            v2 = url.path.startswith("/v2/")
            if v2 and STATE["v1only"]:
                return self.reply(404, json.dumps({"error": {"code": "NOT_FOUND"}}), "application/json")
            mode = STATE["mode"]
            if mode == "503":
                return self.reply(503, json.dumps({"error": {"code": "UNAVAILABLE"}}), "application/json")
            if mode == "junk":
                return self.reply(200, "this is not a server list", "text/plain")
            if mode == "big":
                return self.reply(200, json.dumps({"items": [], "pad": "x" * 70000}), "application/json")
            return self.reply(200, json.dumps(self.listing(v2)), "application/json")
        if url.path == "/ctl/log":
            with LOCK:
                return self.reply(200, "\n".join(LOG) + "\n")
        if url.path == "/ctl/clear":
            with LOCK:
                LOG.clear()
            return self.reply(200, "ok")
        if url.path == "/ctl/mode":
            STATE["mode"] = query.get("m", ["ok"])[0]
            return self.reply(200, "ok")
        if url.path == "/ctl/extras":
            STATE["extras"] = query.get("on", ["0"])[0] == "1"
            return self.reply(200, "ok")
        if url.path == "/ctl/v1only":
            STATE["v1only"] = query.get("on", ["0"])[0] == "1"
            return self.reply(200, "ok")
        if url.path == "/ctl/reverse":
            STATE["reverse"] = query.get("on", ["0"])[0] == "1"
            return self.reply(200, "ok")
        return self.reply(404, "no")


class Quiet(ThreadingHTTPServer):
    def handle_error(self, request, client_address):   # a client that stopped reading (the 70 KB listing) is fine
        pass


def serve(handler):
    server = Quiet(("127.0.0.1", 0), handler)
    server.daemon_threads = True
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server.server_port


def main():
    global N, GAP
    portfile, N, GAP = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]) / 1000.0
    for i in range(1, N + 1):
        PORTS[f"s{i}"] = serve(make_server_handler("server", i))
    PORTS["plain"] = serve(make_server_handler("plain", 0))
    PORTS["old"] = serve(make_server_handler("old", 0))
    PORTS["noping"] = serve(make_server_handler("noping", 0))
    closed = socket.socket()
    closed.bind(("127.0.0.1", 0))
    PORTS["gone"] = closed.getsockname()[1]
    closed.close()   # nobody listens there any more
    PORTS["beholder"] = serve(Beholder)
    lines = [f"beholder {PORTS['beholder']}"] + [f"{k} {v}" for k, v in PORTS.items() if k != "beholder"]
    with open(portfile + ".tmp", "w") as f:
        f.write("\n".join(lines) + "\n")
    import os
    os.replace(portfile + ".tmp", portfile)
    threading.Event().wait()


if __name__ == "__main__":
    main()
