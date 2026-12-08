# The Identity Provider

Status, 2026-12-08: steps 1 and 2 below are built (the `identity` crate, `server identity`); steps 3 to 5 are not.

## Goal

A player has one gamertag, one PIN and one friends list for every game of a network, and the network's game servers
run side by side on one machine:

| Process | Port (example) | What it is |
| --- | --- | --- |
| Identity Provider | 7999 | gamertags, PINs, consent, friends, presence, invitations, reports, bans |
| MKWMP server | 8000 (seat API) + its lobby ports | seats, queue, seat tickets, lobby, matches |
| StarFoxMP server | 8001 (seat API) + its lobby ports | the same, with Star Fox's rules |

All three run the NPLN server program. A game server either keeps its own accounts (**local identity**, as every
server does today) or trusts an Identity Provider (**remote identity**). Each game server's lobby ports (NPLN, Gamesync,
TURN, NAT, voice) are its own config; the mod learns them from that server's `/seat/v1/status` and its lobby. So the
servers never share a port, and the Beholder only needs each server's seat endpoint.

## Who owns what

| The Identity Provider | Each game server |
| --- | --- |
| `registry`: profiles (name, PIN hash), consent, reports, network bans | `roster`: seats, queue, seat tickets, lobby roster |
| friends, friend requests, presence, invitations | its own bans (names and addresses), always |
| identity tokens, and the keys that check them | checking identity tokens |
| its privacy policy (it keeps the personal data) | the lobby |

## The identity origin

Every server has an **identity origin**: the `identity` URL it announces (in its Beholder listing, and in
`/seat/v1/status` for an address the player typed in), or else **its own seat endpoint**. So a server with local
identity is its own Identity Provider, and the mod handles both cases the same way.

## The mod's side

Today the mod keeps an account (name, PIN, consent) **per server** (`acct.<key>`, `account_server_key`), and a PIN
never goes to a server that didn't issue it. The only change is the key: **accounts are kept per identity origin.**

- The profile page creates and signs in to the account **at the Identity Provider**. Registering needs no server: it
  can happen before the player has chosen one.
- When a server is chosen, the mod checks its identity origin. If an account is kept for that origin, it is used with
  no question. If not, the mod asks the player to register or sign in **there** (a self-hosted server with its own
  accounts, say). A player who moves between Infinity Official's MKWMP and StarFoxMP servers, or any server that
  trusts the same Identity Provider, is never asked again.
- A PIN only goes to the identity origin it was issued for. A server that claims another network's Identity Provider
  as its own gets only an identity token addressed to it (below), never the PIN.
- Friends, presence and invitations go to the Identity Provider, so they work before a server is chosen and across
  games ("playing StarFoxMP").
- Existing settings migrate on their own: the official MKWMP server's `acct.<key>` entry becomes the Infinity
  Identity Provider's entry. Its registry seeds the Identity Provider, so the same name and PIN stay valid.

## Identity tokens

Same format as seat tickets (`ticket` crate): `<prefix>.<payload>.<sig>`, Ed25519, base64url.

```json
{"v":1,"iss":"https://id.example.net","kid":"id1","sub":"<name key>","name":"Peppy",
 "aud":"https://play.example.net:8000","iat":1800000000,"exp":1800000600}
```

- The mod asks for one per server: `POST /identity/v1/tokens {"aud": "<the server's seat endpoint>"}`, with its
  Identity Provider sign-in. The token lasts 10 minutes and the mod asks again as needed.
- **`aud` binds the token to one server.** A game server accepts only tokens whose `aud` is its own public endpoint,
  so no server can replay a player's token at another.
- The game server checks the signature against `GET /identity/v1/keys`, which it fetches at start and again when it
  meets an unknown `kid`. **Taking a seat never waits on the Identity Provider.**
- The token also lets its audience read that player's friend names (below), and nothing else.

## How a game server uses the Identity Provider

1. **Taking a seat:** `POST /seat/v1/sessions {"identityToken": "..."}` instead of `{name, pin}`. The server checks
   the token, then its own bans, then seats the player as today. The seat ticket for the lobby doesn't change.
2. **Friends in the lobby:** the lobby roster gives the game each player's friends. The server reads the friend names
   once per seat with the player's token (`GET /identity/v1/friends/names`, bearer = the token, whose `aud` is this
   server), and again when the mod's heartbeat brings a fresh token. Which of those friends are seated here is the
   server's own knowledge, as today.
3. **Reports and network bans:** a server with a key the Identity Provider trusts (`[identity] server_token_file`;
   Infinity Official's servers) forwards voice reports and name-spoofing bans to it, through a queue that survives a
   restart (as `ban_queue_file` does), and fetches the network ban list from time to time. A server without one keeps
   only its own bans.
4. **If the Identity Provider is down,** seated players keep playing and tokens already issued still seat players
   until they expire. New sign-ins and friends wait.

## Compatibility

- **Local identity is the default** and behaves exactly as today: the same `/seat/v1/profiles`, `/presence`,
  `/friends`, `/invites` and `/reports` routes, the same database. A self-hosted server changes nothing.
- **Released mods** (MKWMP 1.9.x) send a name and PIN to the seat server. A server with remote identity keeps those
  routes and forwards them to its Identity Provider (register, sign-in, friends), so released mods keep working on
  Infinity Official. The forwarding goes away once those mod versions are gone.
- **The Beholder** already carries `identity` (InfinityMP/beholder f7f2af0, live).

## Migrating the official MKWMP server

1. The Identity Provider starts from the MKWMP registry. Its tables are identical to NPLN's `seat/src/registry.rs`.
   Take a snapshot with SQLite's backup API (the WAL holds most recent data). On 2026-12-08 the registry held 398
   profiles and 105 friendships.
2. Switch the MKWMP seat server to remote identity and announce `identity`, keeping its announce key
   (`beholder-ed25519.key`), so the Beholder refreshes the listing instead of adding a second one.
3. The StarFoxMP server starts on remote identity from day one: no second registry, no name clashes.

## Building it, in order

1. **Split the code, nothing visible changes.** *Done.* A new crate `identity` takes `registry`, `names`, `presence`,
   `privacy`, friends, invitations and reports out of `seat`. The `seat` server embeds it for local identity, serving
   the same routes. Every existing test passes unchanged.
2. **The Identity Provider program:** *Done.* `server identity [config/identity.toml]` serves under `/identity/v1`:
   - the accounts, as a seat server serves them under `/seat/v1`: `profiles`, `presence`, `privacy`, `friends`,
     `invites`, `reports` and their admin calls (`server admin ... --config identity.toml`);
   - `PUT|DELETE presence/activity` `{"game", "server", "joinable"}`: what the player plays and where; friends see
     `"state": "playing"` with those three fields (a seat server serves it too);
   - `POST tokens {"aud"}` (bearer: the launcher's presence token): an identity token for that server
     (`identity::token`, prefix `nplnid1`);
   - `GET keys`: `{"issuer", "keys": [{"kid", "publicKey"}]}`, what servers check tokens with;
   - `GET friends/names` (bearer: an identity token): `{"name", "friends": [...]}`;
   - `GET status`: `{"kind": "identity", "name", "issuer", "version", "tokenTtlSecs", "privacy"}`.
3. **Remote identity in `seat`:** `[identity] url`; token-based sessions; friend names by token; reports and bans
   forwarded; the old account routes forwarded for released mods; `identity` in `/seat/v1/status` and in the
   announcement.
4. **mod-core:** accounts per identity origin; the profile page against the Identity Provider; friends and presence
   there; the migration of `acct.<key>`.
5. **Deploy on one VM:** the Identity Provider seeded from the MKWMP snapshot; MKWMP (after it moves onto NPLN) and
   StarFoxMP both on remote identity; a port table, and `server host` able to set up all three.
