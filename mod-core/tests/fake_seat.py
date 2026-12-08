"""Adapted from MKWMP 33f39f3 (native/probe/tests/fake_seat.py).
A fake seat server for the account's tests (tests/test_account.c) and a mod's own: profiles with PINs, sign-ins
(presence tokens), seats with a ticket, the privacy policy and the consent to it, in memory, over plain HTTP on
127.0.0.1.

    python fake_seat.py PORTFILE      prints nothing; writes the port it listens on into PORTFILE, serves until killed

Only what src/online/account.c calls through src/seatapi.c, with the seat API's answers and error codes. Names that
make the server answer what a test cannot provoke otherwise are in TRAPS. POST /test/v1/config {enforce?, text?,
legacy?} changes the policy (legacy: a server that says nothing of privacy); it is the fake's own, no server has it.
"""
import hashlib
import json
import random
import re
import sys
import threading
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

NAME = re.compile(r"^[A-Za-z0-9_-]{3,16}$")
LOCK = threading.Lock()
PROFILES = {"Rafa": "222222", "Luz": "333333"}   # name -> PIN; two players already signed up
PRESENCE = {}    # token -> name
SESSIONS = {}    # id -> {key, name}: the seats
POLICY = {"text": "# Privacy\n\nThe fake server keeps a name and the hash of a PIN.\n", "enforce": False, "legacy": False}
ACCEPTED = {}    # name -> the policy version it accepted
RESERVED = {"admin"}
# name (lower case) -> what every profile and sign-in call about it answers: (status, code, headers)
TRAPS = {
    "t_banned": (403, "BANNED", None),
    "t_limited": (429, "RATE_LIMITED", {"Retry-After": "120"}),
    "t_broken": (500, "REGISTRY_ERROR", None),
    "t_refused": (400, "REQUEST_INVALID", None),
    "t_inuse": (409, "NAME_TAKEN", None),
}
# a profile the server purged whose name someone else took between the sign-in (404) and the restore (409)
LAPSED = {"t_lapsed"}
# answers 200 with something that is no seat server's JSON (a captive portal, another service on the port)
GARBAGE = {"t_garbage"}


def version():
    return hashlib.sha256(POLICY["text"].encode()).hexdigest()


def accepted(name):
    return ACCEPTED.get(name) == version()


def canon(name):
    for n in PROFILES:
        if n.lower() == str(name).lower():
            return n
    return None


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def send(self, status, body=None, headers=None):
        data = b"" if body is None else json.dumps(body).encode()
        self.send_response(status)
        for k, v in (headers or {}).items():
            self.send_header(k, v)
        if body is not None:
            self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def error(self, status, code, headers=None):
        self.send(status, {"error": {"code": code, "message": code.lower().replace("_", " ")}}, headers)

    def text(self, status, text, content_type):
        data = text.encode()
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def trapped(self, name):
        """True when name is one of TRAPS or GARBAGE and the answer was sent."""
        key = str(name).lower()
        if key in GARBAGE:
            self.text(200, "<html>Welcome to the hotel Wi-Fi</html>", "text/html")
            return True
        if key in TRAPS:
            status, code, headers = TRAPS[key]
            self.error(status, code, headers)
            return True
        return False

    def body(self):
        n = int(self.headers.get("Content-Length") or 0)
        try:
            return json.loads(self.rfile.read(n) or b"{}")
        except ValueError:
            return {}

    def bearer(self):
        a = self.headers.get("Authorization") or ""
        return a[7:] if a.startswith("Bearer ") else ""

    def view(self, sid):
        s = SESSIONS[sid]
        return {"bootId": "boot", "sessionId": sid, "name": s["name"], "state": "seated", "seatsTotal": 24,
                "seatsFree": 23, "queued": 0, "nextPollMs": 20000,
                "ticket": {"token": "t1.fake." + sid[:8], "expiresAt": 0, "lobby": "lobby.example:443"}, "room": None}

    def do_GET(self):
        with LOCK:
            p = self.path
            m = re.match(r"^/seat/v1/sessions/([^/]+)$", p)
            if m:
                s = SESSIONS.get(m.group(1))
                if not s or s["key"] != self.bearer():
                    return self.error(404, "SESSION_NOT_FOUND")
                return self.send(200, self.view(m.group(1)))
            if p == "/seat/v1/status":
                status = {"bootId": "boot", "name": "fake", "lobbyEndpoint": "lobby.example:443", "seatsTotal": 24,
                          "seated": 0, "queued": 0, "lobbies": {}}
                if not POLICY["legacy"]:
                    status["privacy"] = {"version": version(), "enforced": POLICY["enforce"]}
                return self.send(200, status)
            if p == "/ping":
                return self.send(204)
            if p == "/test/v1/state":   # the fake's own: what the tests look at
                return self.send(200, {"profiles": sorted(PROFILES), "presences": sorted(PRESENCE.values()),
                                       "accepted": sorted(n for n in ACCEPTED if accepted(n))})
            m = re.match(r"^/seat/v1/profiles/([^/]+)$", p)
            if m:
                if self.trapped(m.group(1)):
                    return
                return self.send(200, {"name": m.group(1), "registered": canon(m.group(1)) is not None,
                                       "reserved": m.group(1).lower() in RESERVED})
            return self.error(404, "NOT_FOUND")

    def do_POST(self):
        with LOCK:
            p, b = self.path, self.body()
            if p == "/test/v1/config":   # the fake's own: the tests set the policy
                for k in ("text", "enforce", "legacy"):
                    if k in b:
                        POLICY[k] = b[k]
                return self.send(204)
            if p == "/seat/v1/profiles":
                name = b.get("name", "")
                if not NAME.match(str(name)):
                    return self.error(400, "NAME_INVALID")
                if self.trapped(name):
                    return
                if name.lower() in LAPSED:
                    return self.error(409, "NAME_REGISTERED")
                if name.lower() in RESERVED:
                    return self.error(403, "NAME_RESERVED")
                if canon(name):
                    return self.error(409, "NAME_REGISTERED")
                pin = b.get("pin")   # a purged profile restored with the PIN its player has
                if pin is not None and not re.match(r"^[0-9]{6}$", str(pin)):
                    return self.error(400, "NAME_INVALID")
                pin = pin or "%06d" % random.randrange(10**6)
                PROFILES[name] = pin
                ACCEPTED.pop(name, None)   # a registered-again name starts without consent
                return self.send(201, {"name": name, "pin": pin})
            if p in ("/seat/v1/sessions", "/seat/v1/presence"):
                if self.trapped(b.get("name", "")):
                    return
                name = canon(b.get("name", ""))
                if not name:
                    return self.error(404, "PROFILE_NOT_FOUND")
                if PROFILES[name] != b.get("pin"):
                    return self.error(401, "PIN_WRONG")
                if p == "/seat/v1/sessions":   # a seat, for a mod's own tests of its sign-in
                    if POLICY["enforce"] and not POLICY["legacy"] and not accepted(name):
                        return self.error(403, "PRIVACY_REQUIRED")
                    sid = uuid.uuid4().hex
                    SESSIONS[sid] = {"key": uuid.uuid4().hex, "name": name}
                    return self.send(201, dict(self.view(sid), sessionKey=SESSIONS[sid]["key"]))
                token = uuid.uuid4().hex
                PRESENCE[token] = name
                answer = {"token": token, "name": name, "ttlMs": 90000}
                if not POLICY["legacy"]:
                    answer.update(privacyAccepted=accepted(name), privacyVersion=version(),
                                  privacyEnforced=POLICY["enforce"])
                return self.send(200, answer)
            return self.error(404, "NOT_FOUND")

    def do_PUT(self):
        with LOCK:
            p, b = self.path, self.body()
            if p == "/seat/v1/privacy" and not POLICY["legacy"]:
                me = PRESENCE.get(self.bearer())
                if not me:
                    return self.error(401, "PRESENCE_NOT_FOUND")
                if set(b) - {"accepted", "version"} or not isinstance(b.get("accepted"), bool):
                    return self.send(422)
                if not b["accepted"]:
                    ACCEPTED.pop(me, None)
                    return self.send(204)
                if "version" not in b:
                    return self.error(400, "REQUEST_INVALID")
                if b["version"] != version():
                    return self.send(409, {"error": {"code": "PRIVACY_VERSION", "message": "the policy changed; show the current one",
                                                     "privacyVersion": version()}})
                ACCEPTED[me] = b["version"]
                return self.send(204)
            return self.error(404, "NOT_FOUND")

    def do_DELETE(self):
        with LOCK:
            p, b = self.path, self.body()
            m = re.match(r"^/seat/v1/profiles/([^/]+)$", p)
            if m:
                if self.trapped(m.group(1)):
                    return
                name = canon(m.group(1))
                if not name:
                    return self.error(404, "PROFILE_NOT_FOUND")
                if PROFILES[name] != b.get("pin"):
                    return self.error(403, "PIN_WRONG")
                del PROFILES[name]
                ACCEPTED.pop(name, None)
                for t in [t for t, n in PRESENCE.items() if n == name]:
                    del PRESENCE[t]
                return self.send(204)
            m = re.match(r"^/seat/v1/sessions/([^/]+)$", p)
            if m:
                SESSIONS.pop(m.group(1), None)
                return self.send(204)
            if p == "/seat/v1/presence":
                PRESENCE.pop(self.bearer(), None)
                return self.send(204)
            return self.error(404, "NOT_FOUND")


def main():
    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    with open(sys.argv[1], "w") as f:
        f.write(str(server.server_address[1]))
    server.serve_forever()


if __name__ == "__main__":
    main()
