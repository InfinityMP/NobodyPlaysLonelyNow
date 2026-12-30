# Whose accounts a server uses

A game server keeps accounts of its own (**local identity**, the default) or takes those of an Identity Provider (**remote
identity**, `[identity]` in `config/server.toml`). The Identity Provider and its calls are documented in its own repository,
https://github.com/InfinityMP/identity; this is a server's side of it.

## Settings

- `[identity] url` (the issuer) and `internal_url` (where the server calls it: `http://127.0.0.1:7999` on the same
  machine, so the Identity Provider's per-address limits see each player's address, which the server forwards).
  The server's audience is `[announce] endpoint`: it takes only passes addressed to it, and refuses one that names another game. Keys and the privacy policy are fetched at start, every 5
  minutes, and when a token names an unknown key (at most every 30 s).
- `[identity] also_accept`: other addresses of this server whose tokens it takes too. A server that moves to another
  address lists the old one here while players still have it in their settings; it announces only its endpoint. List
  only addresses that are this server's: a token for an address someone else runs could be replayed here. An
  Identity Provider with `[token] audiences` needs both.
- `[identity] also_issuer`: the Identity Provider's other public URLs, whose tokens the server takes too (same keys,
  another issuer name): for a move, every server gets this first, then the Identity Provider signs as the new one. The server's status and
  announcement name the new one, which mods follow.
- `server host --identity <url>` (or the product's `_IDENTITY` variable) sets this up for a self-hosted server;
  `--identity none` goes back to its own accounts. Tokens are addressed to `--endpoint` (by default
  `http://<public ip>:<seat port>`), so players must add the server by exactly that address: another host name, a LAN
  address or 127.0.0.1 gets 401 `TOKEN_INVALID`.

Passes are checked by the [Infinity SDK](https://github.com/InfinityMP/infinity-sdk), which also keeps the server in the list
(`[announce]`): with a key of its own, or, for a game's official servers, with the app's secret in `[announce] key_file`.

## Taking a seat

- `POST /seat/v1/sessions {"identityToken": "..."}` instead of `{name, pin}`. The server checks the token, then its own bans, then
  seats the player. The seat ticket for the lobby doesn't change. A server with local identity answers 400 `IDENTITY_LOCAL`.
- Either body may carry `"modVersion"` (the mod's release). With a minimum (`[seats] min_mod_version`; `latest_mod_url`, a GitHub
  "latest release" URL read every 10 minutes: only the newest release plays online; the server's own release, when its program called
  `seat::modver::deny_mods_older_than_server`), an older mod, or one that sends none, is refused 403 `UPDATE_REQUIRED`
  (`allow_dev_mods`: "dev" is let in), and `GET /seat/v1/status` names the minimum as `minModVersion`.
- What the player plays on is a number, 1 for a PC, 2 for a Switch, 3 for a PlayStation 5: the token's `platform`, which the Identity Provider has from the software that
  asked for it; when the token has none of those numbers, the body's `"platform"` (`seatapi_set_platform`), which either body may
  carry; without that, a Switch is known by its calls, which name themselves `infinity-switch-game`. It is read once, when the seat
  is taken: a fresh token by `PUT .../identity` leaves it as it was. Servers with their own accounts read it the same way, less the
  token. `GET /seat/v1/lobbies` gives it back on each entry of `players` and `idle`. It is what the game says of itself, signed or
  not: for showing only, never for a rule. A seat that says none, or anything else, is taken all the same, and has no `platform`
  there: not known. The server never says 1 for it; how a list shows a player it doesn't know is the list's own choice.
- Either body may carry `"content"`: what the player's game plays with that others must share to meet it, such as a pack of tracks
  that reuses the stock ones' ids. It is up to 64 hexadecimal digits (a SHA-256, say); absent, `null` or `""` is none. Anything
  else is refused 400 `CONTENT_INVALID`, since taken as none the player would meet players whose content differs. It is kept in
  lower case and signed into each of the seat's npln tickets as the claim `content` (none: no claim, and the ticket is as before).
  A game whose lobby reads tickets of its own (below) gets none of it: its host program says who meets whom. The game's server
  puts a player whose ticket says content only with players whose tickets say the same, in searches, rooms found by id, owner,
  participant or code, and joins; players with none stay together as ever.
  - It holds for the seat's whole session, renewals included: a launcher whose player changes content leaves the seat and joins
    again with the new one.
  - The game says it of itself, unchecked. A client that claims content it doesn't have gets into rooms whose tracks it lacks,
    and races there out of step with the others; it cannot move anyone else.
- A game whose lobby reads tickets of its own gives the seat server their format (`seat::Options::ticket_format`,
  with `seat::serve_with`): each seat's ticket is then made from the player's account (`uid`), gamertag and times,
  renewed past half its life like the server's own. Such a server needs an Identity Provider, and seats no token
  without a `uid` (403 `ACCOUNT_REQUIRED`). Its lobby, which knows players by account, asks the roster call about
  them with `"accounts": [...]`; each seated one comes back with its session and `"account"`. `server::Follow`
  keeps a NEX game's players in step that way (`nex::Accounts::admit`, `npln_server::seats::Seats`).
- `/seat/v1/status` has `"identity": "<url>"` and the Identity Provider's privacy version, and the announcement to the directory
  carries `identity`. The admin routes stay the server's own (its bans).

## Friends

- The lobby roster gives the game each player's friends. The server reads their names once per seat with the player's token, and again
  (at most once a minute) when the mod brings a fresh one: `PUT /seat/v1/sessions/:id/identity {"identityToken"}` (bearer: the session
  key; 204; a token for another player is 401 `TOKEN_INVALID`). A route rather than a header, because the mods' HTTP client sends no headers of
  its own. Which of those friends are seated here is the server's own knowledge.
- A game server without a lobby of this kind has its launcher carry them instead: `PUT /seat/v1/sessions/:id/presence
  {"data"}` (bearer: the session key) leaves what the game shows of where its player is, at most 1024 printable
  characters only that game understands, and answers `{"friends": [{"name", "data"}]}` for the friends seated here.
  Both must have the other as a friend; nothing outlives the seat.

## Bans, and players who no longer play

- The Identity Provider's bans are network bans: a banned player gets no token. The bans a server's lobby makes (name spoofing) are
  the server's own, kept in its `[registry]`. Sending those on to the Identity Provider isn't built.
- A token is checked once, at the seat, and the seat then lives on heartbeats. So every 30 s (`seat::recheck`) the server sends the
  Identity Provider each session's token, and it answers which of those players are gone: deleted, banned, or no longer tied to a
  Discord account where that is asked for. The server ends those sessions, and the lobby, which sees the seat dead at its next roster
  call, also gets the names with the ban list (in memory only, never stored as bans): it expels them and refuses the
  seat ticket they still hold, good for hours. A new seat (the Identity Provider gave a token, so they play), a
  check that finds them playing again, or the end of their last ticket lifts that. Nobody's seat ends when the
  Identity Provider can't be reached or has no seat check, nor when it says more than half the seats at once (and
  more than 5) are gone.

## The mod's side

- **With the Infinity SDK**, its `infinity.h` has the accounts, friends, servers and invitations. The mod asks it for a pass for the server the
  player chose (`infinity_server_pass`), and gives that to `seatapi_join_token` (`mod-core/src/seatapi.h`). `seatapi_session_identity` brings a fresh
  one, from which the server reads the player's friends again.
- **With `seatapi.h` alone:** `seatapi_status` names the server's Identity Provider (`identity`), and `seatapi_accounts_base(server, identity)` makes
  the accounts address of it: the Identity Provider's base address tagged `#identity`, or the server's own when it keeps its accounts itself.
  Every account call takes that address as it is. `seatapi_join_account(server, accounts, name, pin)` takes a pass for that server and joins with
  it, or with name and PIN on a server with accounts of its own.
- **The Identity Provider always comes from the server the player chose**, and a PIN only goes to the one that issued it: a server that claims
  another network's Identity Provider gets a pass addressed to itself, never the PIN.

## Released mods that know no Identity Provider

They send a name and PIN to the seat server. A server with remote identity signs those in at the Identity Provider for a token (its
refusals, such as `PIN_WRONG`, `BANNED` or `PRIVACY_REQUIRED`, are relayed) and forwards `/privacy` and the account routes
(`identity::http::PUBLIC_PATHS`). Their seats' friends are read only at the seat: they send no fresh token.

A server on another machine than its Identity Provider forwards those calls from its own address, because the Identity Provider
believes a forwarded player address only from its own machine: all its released-mod players then share one address's limits. Mods that
know Identity Providers call it directly and aren't affected.
