# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
# Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
# The mod core's additional permission to link a game program applies (ADDITIONAL-TERMS.md, section 3).
"""Adapted from MKWMP 33f39f3 (native/probe/tests/fake_seat.py).
A fake seat server for the client's test (tests/test_seatapi.c) and a mod's own: profiles with PINs, sign-ins
(presence tokens), seats with a ticket, friends and friend requests, the privacy policy and the consent to it, in memory, over plain HTTP on
127.0.0.1.

    python fake_seat.py PORTFILE      prints nothing; writes the port it listens on into PORTFILE, serves until killed

Only what src/seatapi.c calls, with the seat API's answers and error codes. Names that
make the server answer what a test cannot provoke otherwise are in TRAPS. POST /test/v1/config {enforce?, text?,
legacy?, identity?, lobbyCa?, queue?} changes the policy (legacy: a server that says nothing of privacy; identity: the Identity
Provider its status names; lobbyCa: the certificate in its status, "" for none; queue: every
seat waits at this place, 0: none does), POST /test/v1/friends {a, b, kind} makes two names friends or one ask the other, and POST
/test/v1/activity {name, activity} says what one plays (null: nothing); they are the fake's own, no server has them.

It is an Identity Provider too (Identity's docs/identity-provider.md): the same account routes under /identity/v1, its status,
and POST /identity/v1/tokens {aud}; a seat takes {identityToken} as well as {name, pin}. A test reaches it under
another spelling of its address (http://localhost:port) so that it is another identity origin.

It signs in with Discord too, when POST /test/v1/config {discord: true} says so: /discord/oauth/begin, poll and finish,
and the fake's own POST /test/v1/discord, the browser's part for the newest sign-in: {as: name} (a Discord account tied
to that gamertag: this device gets a key), {username} (a new player: the gamertag is chosen), {fail: code}, or
{drop: true} (forgotten, as a lapsed one). A device key signs in wherever the PIN does. A Link Discord (begin {mode:
"link", name, pin}: the PIN proven first) ends with {as: the same name} (tied: done, linked) or {as: another gamertag}
(that Discord account has one: DISCORD_HAS_GAMERTAG).

Its games are registered when POST /test/v1/config {apps: <the site's address>} says so ("": they aren't): a token names a
game, and a sign-in begun with an appKey goes on at the site and ends with a play key, the app "dock"'s for every game (it is
a launcher, and makes one for each: /identity/v1/play-keys), another app's for its own game.
"""
import hashlib
import json
import random
import re
import socket
import sys
import threading
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

NAME = re.compile(r"^[A-Za-z0-9_-]{3,16}$")
LOCK = threading.Lock()
PROFILES = {"Rafa": "222222", "Luz": "333333"}   # name -> PIN; two players already signed up
PRESENCE = {}    # token -> name
SESSIONS = {}    # id -> {key, name}: the seats
POLICY = {"text": "# Privacy\n\nThe fake server keeps a name and the hash of a PIN.\n", "enforce": False, "legacy": False,
          "identity": "", "discord": False, "apps": "", "queue": 0,
          # what a mod must make its game trust; not a real certificate, only bytes a test can compare
          "lobbyCa": "-----BEGIN CERTIFICATE-----\nMIIBC8r+AQIDBAUG\n-----END CERTIFICATE-----\n"}
TOKENS = {}      # identity token -> (name, aud)
CALLS = {"identity": 0, "seat_accounts": 0, "token_seats": 0, "aud": "", "status": 0, "game": "", "appKey": "", "modVersion": "", "platform": "",
         "activity": "", "fresh": 0}   # what the tests look at
ACCOUNT_ROUTES = re.compile(r"^/(profiles|presence|privacy|friends|reports|invites|players)(/|\?|$)")


def play_key(name, game, parent=None):
    """A new play key of name, as an Identity Provider makes them: (its id, the key)."""
    kid = uuid.uuid4().hex[:8]
    key = "d.%s.%s" % (kid, uuid.uuid4().hex)
    DEVICES[key] = name
    PLAY[key] = {"id": kid, "game": game, "parent": parent}
    return kid, key


ACCEPTED = {}    # name -> the policy version it accepted
FRIENDS = set()  # frozenset({a, b}): two names that are friends
REQUESTS = set() # (from, to): a friend request waiting
AVATAR = {}      # name -> the avatarUrl an Identity Provider's list gives a friend tied to Discord
REPORTS = {}     # name -> the open report it filed
ACTIVITY = {}    # name -> what an Identity Provider's list says of a friend who plays: {game, gameName?, server, joinable}
DEVICES = {}     # device key -> name: the keys Discord sign-ins gave
SIGNINS = {}     # poll token -> {code, device, state, link, ...}: the Discord sign-ins that run, the newest last
PLAY = {}        # play key (in DEVICES too) -> {id, game (None: every one), parent (the id of the key that made it)}
SIGNED = {}      # presence token -> what it signed in with
LINKED = set()   # gamertags made with a PIN that Link Discord tied
VISIBLE = {}     # name -> who sees its friends list ("members" when not set)
CHANGES = [0]    # counts the changes of the two above: the friends list's cursor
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


def touch():
    CHANGES[0] += 1


def friend_entry(name):
    if name in ACTIVITY:
        e = dict(ACTIVITY[name], name=name, state="playing")
    else:
        e = {"name": name, "state": friend_state(name)}
    if name in AVATAR:
        e["avatarUrl"] = AVATAR[name]
    return e


def friend_state(name):
    if any(s["name"] == name for s in SESSIONS.values()):
        return "playing"
    return "online" if name in PRESENCE.values() else "offline"


def forget_friends(name):
    for pair in [p for p in FRIENDS if name in p]:
        FRIENDS.discard(pair)
    for req in [r for r in REQUESTS if name in r]:
        REQUESTS.discard(req)
    touch()


def secret_ok(name, given):
    """The PIN of name, or a key of one of its devices."""
    return PROFILES.get(name) == given or (given in DEVICES and DEVICES[given] == name)


def canon(name):
    for n in PROFILES:
        if n.lower() == str(name).lower():
            return n
    return None


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def send(self, status, body=None, headers=None):
        data = b"" if body is None else json.dumps(body, ensure_ascii=False).encode()   # raw UTF-8, as the real server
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

    def route(self):
        """The path, an Identity Provider's account routes read as the seat server's (the same routes), counted."""
        p = self.path
        if p.startswith("/identity/v1/"):
            CALLS["identity"] += 1
            return "/seat/v1" + p[len("/identity/v1"):]
        if p.startswith("/seat/v1/") and ACCOUNT_ROUTES.match(p[len("/seat/v1"):]):
            CALLS["seat_accounts"] += 1
        return p

    def bearer(self):
        a = self.headers.get("Authorization") or ""
        return a[7:] if a.startswith("Bearer ") else ""

    def friend_caller(self):
        """The signed-in name of a friends route, or None with the refusal sent."""
        me = PRESENCE.get(self.bearer())
        if not me:
            self.error(401, "PRESENCE_NOT_FOUND")
            return None
        if POLICY["enforce"] and not POLICY["legacy"] and not accepted(me):
            self.error(403, "PRIVACY_REQUIRED")
            return None
        return me

    def view(self, sid):
        s = SESSIONS[sid]
        if POLICY["queue"]:
            return {"bootId": "boot", "sessionId": sid, "name": s["name"], "state": "queued", "position": POLICY["queue"],
                    "seatsTotal": 24, "seatsFree": 0, "queued": POLICY["queue"], "nextPollMs": 5000, "ticket": None, "room": None}
        return {"bootId": "boot", "sessionId": sid, "name": s["name"], "state": "seated", "seatsTotal": 24,
                "seatsFree": 23, "queued": 0, "nextPollMs": 20000,
                "ticket": {"token": "t1.fake." + sid[:8], "expiresAt": 0, "lobby": "lobby.example:443"}, "room": None}

    def do_GET(self):
        with LOCK:
            p = self.route()
            m = re.match(r"^/seat/v1/sessions/([^/]+)$", p)
            if m:
                s = SESSIONS.get(m.group(1))
                if not s or s["key"] != self.bearer():
                    return self.error(404, "SESSION_NOT_FOUND")
                return self.send(200, self.view(m.group(1)))
            m = re.match(r"^/seat/v1/sessions/([^/]+)/room$", p)
            if m:   # the player, somebody on what this client does not know, somebody not known, and the largest id
                s = SESSIONS.get(m.group(1))
                if not s or s["key"] != self.bearer():
                    return self.error(404, "SESSION_NOT_FOUND")
                return self.send(200, {"players": [{"ussid": 3, "platform": 3}, {"ussid": 5, "platform": 9}, {"ussid": 8},
                                                   {"ussid": 4294967295, "platform": 2}]})
            if p == "/seat/v1/status":
                CALLS["status"] += 1
                status = {"bootId": "boot", "name": "fake", "lobbyEndpoint": "lobby.example:443", "seatsTotal": 24,
                          "seated": 0, "queued": 0, "lobbies": {}}
                if not POLICY["legacy"]:
                    status["privacy"] = {"version": version(), "enforced": POLICY["enforce"]}
                if POLICY["identity"]:
                    status["identity"] = POLICY["identity"]
                if POLICY["discord"]:
                    status["discordSignIn"] = True
                if POLICY["lobbyCa"]:
                    status["lobbyCa"] = POLICY["lobbyCa"]
                return self.send(200, status)
            if p == "/seat/v1/reports":
                me = self.friend_caller()
                return me and self.send(200, {"report": REPORTS.get(me)})
            if p == "/ping":
                return self.send(204)
            if p == "/privacy" and not POLICY["legacy"]:
                return self.text(200, POLICY["text"], "text/markdown; charset=utf-8")
            if p.split("?")[0] == "/seat/v1/friends":   # answered at once, whatever `since` says: no long poll here
                me = self.friend_caller()
                if not me:
                    return
                friends = sorted(n for pair in FRIENDS if me in pair for n in pair if n != me)
                answer = {"cursor": str(CHANGES[0]),
                          "friends": [friend_entry(n) for n in friends],
                          "incoming": [{"name": a} for a, b in sorted(REQUESTS) if b == me],
                          "outgoing": [{"name": b} for a, b in sorted(REQUESTS) if a == me]}
                if me in AVATAR:
                    answer["myAvatarUrl"] = AVATAR[me]
                return self.send(200, answer)
            m = re.match(r"^/seat/v1/players/([^/]+)$", p)
            if m:   # as an Identity Provider answers: its keys in alphabetical order, the friends before the name
                me = self.friend_caller()
                if not me:
                    return
                who = me if m.group(1) == "me" else canon(m.group(1))
                if not who:
                    return self.error(404, "PROFILE_NOT_FOUND")
                theirs = sorted(n for pair in FRIENDS if who in pair for n in pair if n != who)
                rel = "owner" if who == me else "friend" if frozenset({me, who}) in FRIENDS else "member"
                vis = VISIBLE.get(who, "members")
                if rel != "owner" and vis == "me":
                    friends = None
                elif rel == "owner":
                    friends = [{"avatarUrl": AVATAR.get(n), "game": ACTIVITY.get(n, {}).get("game"),
                                "gameName": ACTIVITY.get(n, {}).get("gameName"), "name": n, "state": friend_entry(n)["state"]}
                               for n in theirs]
                else:
                    friends = [{"avatarUrl": AVATAR.get(n), "name": n} for n in theirs]
                online = playing = None
                if rel != "member":
                    online = who in PRESENCE.values() or who in ACTIVITY
                    a = ACTIVITY.get(who)
                    if a:
                        playing = {"course": None, "game": a["game"], "inLobby": False, "kind": None, "kindName": None,
                                   "state": None, "stateName": None, "title": a.get("gameName")}
                return self.send(200, {"avatarUrl": AVATAR.get(who), "friends": friends, "friendsVisibility": vis,
                                       "name": who, "online": online, "playing": playing, "relation": rel})
            if p == "/test/v1/state":   # the fake's own: what the tests look at
                return self.send(200, {"profiles": sorted(PROFILES), "presences": sorted(PRESENCE.values()),
                                       "devices": sorted(DEVICES.values()),
                                       "signinDevices": [s["device"] for s in SIGNINS.values()], "linked": sorted(LINKED),
                                       "accepted": sorted(n for n in ACCEPTED if accepted(n)), "calls": CALLS})
            m = re.match(r"^/seat/v1/profiles/([^/]+)$", p)
            if m:
                if self.trapped(m.group(1)):
                    return
                return self.send(200, {"name": m.group(1), "registered": canon(m.group(1)) is not None,
                                       "reserved": m.group(1).lower() in RESERVED})
            return self.error(404, "NOT_FOUND")

    def do_POST(self):
        with LOCK:
            p, b = self.route(), self.body()
            if p == "/test/v1/config":   # the fake's own: the tests set the policy
                for k in ("text", "enforce", "legacy", "identity", "lobbyCa", "discord", "apps", "queue"):
                    if k in b:
                        POLICY[k] = b[k]
                return self.send(204)
            if p == "/test/v1/friends":   # the fake's own: {a, b, kind: "friends" | "request" (a asks b) | "none"}
                a, c = canon(b.get("a", "")), canon(b.get("b", ""))
                if not a or not c:
                    return self.error(404, "FRIEND_UNKNOWN")
                FRIENDS.discard(frozenset((a, c)))
                REQUESTS.discard((a, c))
                REQUESTS.discard((c, a))
                if b.get("kind") == "friends":
                    FRIENDS.add(frozenset((a, c)))
                elif b.get("kind") == "request":
                    REQUESTS.add((a, c))
                touch()
                return self.send(204)
            if p == "/test/v1/discord":   # the fake's own: what the player did in the browser, for the newest sign-in
                if not SIGNINS:
                    return self.error(404, "SIGN_IN_NOT_FOUND")
                poll = list(SIGNINS)[-1]
                s = SIGNINS[poll]
                if b.get("drop"):
                    del SIGNINS[poll]
                elif b.get("fail"):
                    s.update(state="failed", failCode=b["fail"])
                elif s.get("link") and canon(b.get("as", "")):   # Link Discord: tied, or that account has another
                    has = canon(b["as"])
                    if has == s["link"]:
                        LINKED.add(has)
                        s.update(state="linked", name=has)
                    else:
                        s.update(state="failed", failCode="DISCORD_HAS_GAMERTAG", gamertag=has)
                elif canon(b.get("as", "")) and s["app"]:
                    s.update(state="done", name=canon(b["as"]),
                             playKey=play_key(canon(b["as"]), None if s["app"] == "dock" else s["app"])[1])
                elif canon(b.get("as", "")):
                    key = "d.%s.%s" % (uuid.uuid4().hex[:8], uuid.uuid4().hex)
                    DEVICES[key] = canon(b["as"])
                    s.update(state="done", name=canon(b["as"]), deviceKey=key)
                else:
                    s.update(state="choose", suggested=b.get("username", "Player"), discordName=b.get("username", "Player"))
                return self.send(204)
            if p == "/seat/v1/discord/oauth/begin" and POLICY["discord"]:
                link = None
                if b.get("mode") == "link":   # the gamertag proven with its PIN first
                    link = canon(str(b.get("name", "")))
                    if not link:
                        return self.error(404, "NOT_FOUND")
                    if link in LINKED:
                        return self.error(409, "GAMERTAG_HAS_DISCORD")
                    if PROFILES.get(link) != str(b.get("pin", "")):
                        return self.error(401, "PIN_WRONG")
                poll = uuid.uuid4().hex
                code = "".join(random.choice("23456789ABCDEFGHJKMNPQRSTUVWXYZ") for _ in range(8))
                app = str(b.get("appKey", "")).split("_")[1:2] if POLICY["apps"] and not link else []
                if app == ["gone"]:
                    return self.error(403, "APP_KEY_ENDED")
                SIGNINS[poll] = {"code": code, "device": str(b.get("device", "")), "state": "waiting", "link": link, "app": "".join(app)}
                answer = {"code": code, "shownCode": code[:4] + "-" + code[4:], "url": "http://%s/link" % self.headers["Host"],
                          "pollToken": poll, "expiresIn": 600, "interval": 1}
                if app:
                    answer.update(url="%s/authorize?code=%s" % (POLICY["apps"], code), app={"id": app[0], "name": "An App"})
                return self.send(200, answer)
            if p in ("/seat/v1/discord/oauth/poll", "/seat/v1/discord/oauth/finish") and POLICY["discord"]:
                poll = str(b.get("pollToken", ""))
                s = SIGNINS.get(poll)
                if not s:
                    return self.error(404, "SIGN_IN_NOT_FOUND")
                if p.endswith("/finish"):
                    if s["state"] != "choose":
                        return self.error(409, "SIGN_IN_NOT_READY")
                    name = str(b.get("name", ""))
                    if not NAME.match(name):
                        return self.error(400, "NAME_INVALID")
                    if canon(name) or name.lower() in RESERVED:
                        return self.error(409, "NAME_REGISTERED")
                    PROFILES[name] = "%06d" % random.randrange(10**6)
                    del SIGNINS[poll]
                    return self.send(200, {"state": "done", "name": name, "pin": PROFILES[name], "created": True})
                if s["state"] == "choose":
                    return self.send(200, {"state": "choose", "suggested": s["suggested"], "discordName": s["discordName"]})
                if s["state"] == "done":
                    del SIGNINS[poll]
                    what = "playKey" if "playKey" in s else "deviceKey"
                    return self.send(200, {"state": "done", "name": s["name"], what: s[what], "created": False})
                if s["state"] == "linked":
                    del SIGNINS[poll]
                    return self.send(200, {"state": "done", "name": s["name"], "linked": True})
                if s["state"] == "failed":
                    del SIGNINS[poll]
                    if s.get("gamertag"):
                        return self.send(200, {"state": "failed", "code": s["failCode"], "gamertag": s["gamertag"],
                                               "message": "This Discord account already has a gamertag: %s" % s["gamertag"]})
                    return self.send(200, {"state": "failed", "code": s["failCode"], "message": "refused"})
                return self.send(200, {"state": "waiting"})
            if p == "/test/v1/avatar":
                AVATAR.pop(b["name"], None)
                if b.get("avatarUrl") is not None:
                    AVATAR[b["name"]] = b["avatarUrl"]
                touch()
                return self.send(204)
            if p == "/test/v1/activity":
                ACTIVITY.pop(b["name"], None)
                if b.get("activity"):
                    ACTIVITY[b["name"]] = b["activity"]
                touch()
                return self.send(204)
            if p == "/seat/v1/reports":
                me = self.friend_caller()
                if not me:
                    return
                other = canon(b.get("name", ""))
                if not other:
                    return self.error(404, "REPORT_UNKNOWN")
                if other == me:
                    return self.error(400, "REPORT_SELF")
                if me in REPORTS:
                    return self.error(409, "REPORT_ACTIVE")
                REPORTS[me] = {"reported": other, "reason": b.get("reason"), "status": "open", "kind": b.get("kind", "voice"), "created": 1}
                return self.send(201, {"report": REPORTS[me]})
            if p == "/seat/v1/friends":
                me = self.friend_caller()
                if not me:
                    return
                if self.trapped(b.get("name", "")):
                    return
                other = canon(b.get("name", ""))
                if not other:
                    return self.error(404, "FRIEND_UNKNOWN")
                if other == me:
                    return self.error(400, "FRIEND_SELF")
                if frozenset((me, other)) in FRIENDS:
                    return self.error(409, "FRIEND_EXISTS")
                if (me, other) in REQUESTS:
                    return self.error(409, "FRIEND_PENDING")
                touch()
                if (other, me) in REQUESTS:   # they asked first: friends now
                    REQUESTS.discard((other, me))
                    FRIENDS.add(frozenset((me, other)))
                    return self.send(200, {"name": other, "state": "friends"})
                REQUESTS.add((me, other))
                return self.send(201, {"name": other, "state": "pending"})
            m = re.match(r"^/seat/v1/friends/([^/]+)/accept$", p)
            if m:
                me = self.friend_caller()
                if not me:
                    return
                other = canon(m.group(1))
                if not other or (other, me) not in REQUESTS:
                    return self.error(404, "REQUEST_NOT_FOUND")
                REQUESTS.discard((other, me))
                FRIENDS.add(frozenset((me, other)))
                touch()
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
            if p == "/seat/v1/tokens":   # the Identity Provider's: a token for one server, consent first
                me = self.friend_caller()
                if not me:
                    return
                CALLS["game"], CALLS["appKey"] = str(b.get("game", "")), str(b.get("appKey", ""))
                if set(b) - ({"aud", "game", "appKey"} if POLICY["apps"] else {"aud"}):
                    return self.send(422)   # one from before apps knows no such word
                if str(b.get("appKey", "")).startswith("app_gone_"):
                    return self.error(403, "APP_KEY_ENDED")
                if POLICY["apps"] and not b.get("game"):   # (one that no longer takes the mods from before apps)
                    return self.error(403, "APP_REQUIRED")
                if PLAY.get(SIGNED.get(self.bearer()), {}).get("game") not in (None, b.get("game")):
                    return self.error(403, "KEY_LIMITED")
                token = "nplnid1.%s.%s" % (uuid.uuid4().hex, uuid.uuid4().hex)
                TOKENS[token] = (me, str(b.get("aud", "")))
                return self.send(200, {"token": token, "name": me, "aud": TOKENS[token][1], "expiresAt": 0})
            if p == "/seat/v1/play-keys":
                me = self.friend_caller()
                if not me:
                    return
                own, game = PLAY.get(SIGNED.get(self.bearer())), b.get("game")
                if own and (own["game"] or own["parent"]):
                    return self.error(403, "KEY_LIMITED")
                if own and not game:
                    return self.error(400, "GAME_INVALID")
                if own and game == "nobodys":
                    return self.error(403, "APP_UNKNOWN")
                for k in [k for k, v in PLAY.items() if own and v["parent"] == own["id"] and v["game"] == game]:
                    del DEVICES[k], PLAY[k]   # a launcher has one for each game
                kid, key = play_key(me, game, own and own["id"])
                return self.send(201, {"id": kid, "key": key, "game": game})
            if p == "/seat/v1/sessions" and "identityToken" in b:   # a seat on a server that trusts an Identity Provider
                held = TOKENS.get(b["identityToken"])
                if not held:
                    return self.error(401, "TOKEN_INVALID")
                CALLS["token_seats"] += 1
                CALLS["platform"] = json.dumps(b["platform"]) if "platform" in b else ""
                CALLS["aud"] = held[1]
                sid = uuid.uuid4().hex
                SESSIONS[sid] = {"key": uuid.uuid4().hex, "name": held[0]}
                return self.send(201, dict(self.view(sid), sessionKey=SESSIONS[sid]["key"]))
            if p in ("/seat/v1/sessions", "/seat/v1/presence"):
                if self.trapped(b.get("name", "")):
                    return
                name = canon(b.get("name", ""))
                if not name:
                    return self.error(404, "PROFILE_NOT_FOUND")
                if not secret_ok(name, b.get("pin")):
                    return self.error(401, "PIN_WRONG")
                if p == "/seat/v1/sessions":   # a seat, for a mod's own tests of its sign-in
                    CALLS["modVersion"] = str(b.get("modVersion", ""))
                    CALLS["platform"] = json.dumps(b["platform"]) if "platform" in b else ""
                    if POLICY["enforce"] and not POLICY["legacy"] and not accepted(name):
                        return self.error(403, "PRIVACY_REQUIRED")
                    sid = uuid.uuid4().hex
                    SESSIONS[sid] = {"key": uuid.uuid4().hex, "name": name}
                    return self.send(201, dict(self.view(sid), sessionKey=SESSIONS[sid]["key"]))
                token = uuid.uuid4().hex
                PRESENCE[token] = name
                SIGNED[token] = str(b.get("pin", ""))
                touch()
                answer = {"token": token, "name": name, "ttlMs": 90000}
                if POLICY["apps"]:
                    answer["apps"] = True
                if SIGNED[token] in PLAY:
                    answer.update(onlyPlays=True, onlyGame=PLAY[SIGNED[token]]["game"])
                    if answer["onlyGame"]:   # "dock", the launcher, has one for every game, and removes friends
                        answer["keepsFriends"] = True
                if not POLICY["legacy"]:
                    answer.update(privacyAccepted=accepted(name), privacyVersion=version(),
                                  privacyEnforced=POLICY["enforce"])
                return self.send(200, answer)
            return self.error(404, "NOT_FOUND")

    def do_PUT(self):
        with LOCK:
            p, b = self.route(), self.body()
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
            if p == "/seat/v1/presence/activity":
                me = self.friend_caller()
                if not me:
                    return
                CALLS["activity"] = "%s %s %s" % (b.get("game"), b.get("server"), b.get("joinable"))
                return self.send(204)
            m = re.match(r"^/seat/v1/sessions/([^/]+)/identity$", p)
            if m:
                s = SESSIONS.get(m.group(1))
                if not s or s["key"] != self.bearer():
                    return self.error(404, "SESSION_NOT_FOUND")
                if b.get("identityToken") not in TOKENS:
                    return self.error(401, "TOKEN_INVALID")
                CALLS["fresh"] += 1
                return self.send(204)
            if p == "/seat/v1/players/me/friends-visibility":
                me = self.friend_caller()
                if not me:
                    return
                if set(b) != {"friendsVisibility"} or b["friendsVisibility"] not in ("everyone", "members", "me"):
                    return self.error(400, "VISIBILITY_INVALID")
                VISIBLE[me] = b["friendsVisibility"]
                return self.send(200, {"friendsVisibility": VISIBLE[me]})
            return self.error(404, "NOT_FOUND")

    def do_DELETE(self):
        with LOCK:
            p, b = self.route(), self.body()
            m = re.match(r"^/seat/v1/profiles/([^/]+)$", p)
            if m:
                if self.trapped(m.group(1)):
                    return
                name = canon(m.group(1))
                if not name:
                    return self.error(404, "PROFILE_NOT_FOUND")
                if not secret_ok(name, b.get("pin")):
                    return self.error(403, "PIN_WRONG")
                del PROFILES[name]
                for k in [k for k, n in DEVICES.items() if n == name]:
                    del DEVICES[k]
                forget_friends(name)
                ACCEPTED.pop(name, None)
                for t in [t for t, n in PRESENCE.items() if n == name]:
                    del PRESENCE[t]
                return self.send(204)
            m = re.match(r"^/seat/v1/play-keys/([^/]+)$", p)
            if m:
                me = self.friend_caller()
                if not me:
                    return
                own, theirs = PLAY.get(SIGNED.get(self.bearer())), {k: v for k, v in PLAY.items() if DEVICES.get(k) == me}
                it = [v for v in theirs.values() if v["id"] == m.group(1)]
                if not it:
                    return self.error(404, "KEY_NOT_FOUND")
                if own and own["id"] not in (it[0]["id"], it[0]["parent"]):
                    return self.error(403, "KEY_LIMITED")
                for k in [k for k, v in theirs.items() if m.group(1) in (v["id"], v["parent"])]:
                    del DEVICES[k], PLAY[k]
                return self.send(204)
            m = re.match(r"^/seat/v1/sessions/([^/]+)$", p)
            if m:
                SESSIONS.pop(m.group(1), None)
                return self.send(204)
            if p == "/seat/v1/presence/activity":
                CALLS["activity"] = ""
                return self.send(204)
            if p == "/seat/v1/reports":
                me = self.friend_caller()
                if not me:
                    return
                if not REPORTS.pop(me, None):
                    return self.error(404, "REPORT_NOT_FOUND")
                return self.send(204)
            if p == "/seat/v1/presence":
                PRESENCE.pop(self.bearer(), None)
                touch()
                return self.send(204)
            m = re.match(r"^/seat/v1/friends/([^/]+)$", p)
            if m:   # a friendship ended, a request declined or cancelled
                me = self.friend_caller()
                if not me:
                    return
                other = canon(m.group(1))
                had = other and (frozenset((me, other)) in FRIENDS or (me, other) in REQUESTS or (other, me) in REQUESTS)
                if not had:
                    return self.error(404, "REQUEST_NOT_FOUND")
                if frozenset((me, other)) in FRIENDS and PLAY.get(SIGNED.get(self.bearer()), {}).get("game"):
                    return self.error(403, "KEY_LIMITED")
                FRIENDS.discard(frozenset((me, other)))
                REQUESTS.discard((me, other))
                REQUESTS.discard((other, me))
                touch()
                return self.send(204)
            return self.error(404, "NOT_FOUND")


class Server6(ThreadingHTTPServer):
    address_family = socket.AF_INET6


def main():
    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    port = server.server_address[1]
    try:   # ::1 too, on the same port: "localhost" (the tests' other spelling) tries it first on Windows, 2 s apart
        six = Server6(("::1", port), Handler)
        threading.Thread(target=six.serve_forever, daemon=True).start()
    except OSError:
        pass
    with open(sys.argv[1], "w") as f:
        f.write(str(port))
    server.serve_forever()


if __name__ == "__main__":
    main()
