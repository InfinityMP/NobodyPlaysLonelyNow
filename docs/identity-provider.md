# The Identity Provider

Status, 2026-12-10: built and live. The Identity Provider runs at https://id.anarqz.dev (shown to players as
"Infinity"), and the official MKWMP and StarFoxMP servers trust it, since MKWMP 2.0.0 and StarFoxMP 0.3.0.

## Goal

A player has one gamertag, one PIN and one friends list for every game of a network, and the network's game servers
run side by side on one machine:

| Process | Port (example) | What it is |
| --- | --- | --- |
| Identity Provider | 7999 | gamertags, PINs, consent, friends, presence, invitations, reports, bans |
| MKWMP server | 7000 (seat API) + its lobby ports | seats, queue, seat tickets, lobby, matches |
| StarFoxMP server | 7001 (seat API) + its lobby ports | the same, with Star Fox's rules |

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

- **The Identity Provider always comes from the server the player chose.** The mod has no Identity Provider of its
  own and never asks the player to pick one: playing on a server means using the accounts that server trusts.
- The flow: the mod asks the Beholder for its game's servers (`starfoxmp`, say). Each listing gives the server's
  address, its seats (players, capacity, queue) and its `identity`. The player picks a server; the mod now knows
  that server's Identity Provider and registers or signs in **there** (name and PIN). Then it connects to the game
  server, which checks the token and gives a seat or a place in line. Registering needs no free seat.
- If an account is already kept for that server's identity origin, it is used with no question. A player who moves
  between Infinity Official's MKWMP and StarFoxMP servers, or any servers naming the same Identity Provider, is never
  asked again. A self-hosted server with its own accounts is its own origin: the player registers there.
- A PIN only goes to the identity origin it was issued for. A server that claims another network's Identity Provider
  as its own gets only an identity token addressed to it (below), never the PIN.
- Friends, presence and invitations go to the chosen server's Identity Provider, so they reach friends on every
  server and game that trusts it ("playing StarFoxMP").
- A server that adopts an Identity Provider later, or a mod updated from a version that knew none: `servers_follow`,
  which each mod calls once at its start, asks the chosen server's status and follows what it names.
- Existing settings migrate on their own: the official MKWMP server's `acct.<key>` entry becomes the Infinity
  Identity Provider's entry. An Identity Provider that doesn't know the name answers `PROFILE_NOT_FOUND`, and the mod
  registers it there again with the saved PIN (MKWMP 1.9.3 does the same through its server). Friends don't come along,
  and someone else may have taken the name.

## Identity tokens

Same format as seat tickets (`ticket` crate): `<prefix>.<payload>.<sig>`, Ed25519, base64url. The `identity-token` crate signs and checks them.

```json
{"v":1,"iss":"https://id.example.net","kid":"id1","sub":"<name key>","uid":"<account id>","name":"Peppy",
 "aud":"https://play.example.net:8000","iat":1800000000,"exp":1800000600}
```

- The mod asks for one per server: `POST /identity/v1/tokens {"aud": "<the server's seat endpoint>"}`, with its
  Identity Provider sign-in. The token lasts 10 minutes and the mod asks again as needed.
- **`aud` binds the token to one server.** A game server accepts only tokens whose `aud` is its own public endpoint,
  so no server can replay a player's token at another.
- **An Identity Provider may serve only its own servers:** `[token] audiences` lists their seat endpoints, exactly as
  each server's `[beholder] endpoint`. A token for any other server is refused (`403 AUDIENCE_NOT_ALLOWED`), so such a
  server keeps its own accounts. Without the list, any server may take its accounts.
- The game server checks the signature against `GET /identity/v1/keys`, which it fetches at start and again when it
  meets an unknown `kid`. **Taking a seat never waits on the Identity Provider.**
- **`uid` is the account; `sub` and `name` are only its name.** The id is random (32 hex digits), made at
  registration, the same for the account's whole life and never given to another. A gamertag unused for
  `expire_days` (365 by default at an Identity Provider) or deleted can be registered by someone else, who gets a new
  `uid`. A game server that keeps data for a player keeps it under (`iss`, `uid`). Nothing tells a server that an
  account is gone: it needs its own rule for data nobody uses.
- The token also lets its audience read that player's friend names (below), and nothing else.
- **`game` says which game it is for**, when it was asked for with one (`{"aud", "game"}`) or with a play key ("Keys that
  only play", below). A server takes no token of another game. One without `game` is good for any, which is what released
  mods send. The id is the one the Identity Provider keeps the game under (`[game_aliases]`): `GET /keys` carries those as
  `gameAliases`, so a server whose game has another id takes both.
- **`app` says which app asked for it**, when the player signed in to that app with its app key ("Apps"). A service that tells
  the token's bearer about other players then tells no Discord id, nor an address that holds one ("Pictures that name
  nobody"). Without it, the player's own launcher asked, or a game from before apps.

### Replacing the signing key

`[token] also_keys` lists other keys, each `kid:public-key` (as `server keygen` prints it). They are published by `GET
/keys` and tokens they signed are taken, but none is signed with. Servers fetch the keys every 5 minutes, and again when a
token names one they don't know. To replace a key with nobody signed out:

1. Make the next one (`server keygen id2`), and list it: `also_keys = ["id2:<its public key>"]`. Restart.
2. Ten minutes later sign with it: `kid = "id2"`, its file, and the old one listed: `also_keys = ["id1:<its public
   key>"]`. Restart.
3. A day later (a token's life, and the seats checked with old tokens) drop the old one from the list.

When a key has leaked, skip step 1 and never list it: every server that asks again stops taking it.

## How a game server uses the Identity Provider

1. **Taking a seat:** `POST /seat/v1/sessions {"identityToken": "..."}` instead of `{name, pin}`. The server checks
   the token, then its own bans, then seats the player as today. The seat ticket for the lobby doesn't change.
   A game whose lobby reads tickets of its own gives the seat server their format (`seat::Options::ticket_format`,
   with `seat::serve_with`): each seat's ticket is then made from the player's account (`uid`), gamertag and times,
   renewed past half its life like the server's own. Such a server needs an Identity Provider, and seats no token
   without a `uid` (403 `ACCOUNT_REQUIRED`). Its lobby, which knows players by account, asks the roster call about
   them with `"accounts": [...]`; each seated one comes back with its session and `"account"`. `server::Follow`
   keeps a NEX game's players in step that way (`nex::Accounts::admit`, `nex::seats::Seats`).
2. **Friends in the lobby:** the lobby roster gives the game each player's friends. The server reads the friend names
   once per seat with the player's token (`GET /identity/v1/friends/names`, bearer = the token, whose `aud` is this
   server), and again when the mod brings a fresh token (`PUT /seat/v1/sessions/:id/identity`). Which of those friends are seated here is the
   server's own knowledge, as today.
   Besides `friends` (names), the answer has `friendAccounts`: `[{"name", "uid"}]`. With `[token] friend_ids_for` only
   the servers listed there get those: an account id is for life and the same everywhere, so a server that isn't the
   network's own learns none of people who never came to it.
   Any server asks about the players it has instead: `POST /identity/v1/seats/friends {"token", "among": [uid, …]}` (at most
   400, from their own tokens) answers `{"uid", "friends": [uid, …]}`, those among them who are friends of the token's
   player. The token must be in date.
   A game server without an NPLN lobby has its launcher carry them instead: `PUT /seat/v1/sessions/:id/presence
   {"data"}` (bearer: the session key) leaves what the game shows of where its player is, at most 1024 printable
   characters only that game understands, and answers `{"friends": [{"name", "data"}]}` for the friends seated here.
   Both must have the other as a friend; nothing outlives the seat.
   **Invitations** name their game: `POST invites {"to", "data", "game": "starfoxmp"}`, taken with
   `GET invites?game=starfoxmp`. A game only takes its own; a client that names none only takes those sent without one.
   A game that changed its id has the new one in the Identity Provider's `[game_aliases]` (`spaceanimalsmp =
   "starfoxmp"`): both ids are then one game, for invitations and for what friends see.
3. **Reports and bans:** players file reports with the Identity Provider (released launchers through the forwarded
   `/seat/v1/reports`), and its bans are network bans: a banned player gets no token, so within a token's lifetime
   no server seats them. The bans a game server's lobby makes (name spoofing) are the server's own, kept in its
   `[registry]`. *Not built:* a server with a key the Identity Provider trusts (`[identity] server_token_file`)
   forwarding those bans to it, to make them network bans.
4. **Seated players who no longer play** (`seat::recheck`): a token is checked once, at the seat, and the seat then
   lives on heartbeats. So every 30 s the server sends the Identity Provider each session's identity token (the one
   it sat down with, or the mod's fresher one), `POST /identity/v1/seats/check {"aud", "tokens"}`, and it answers
   which of those players are gone: account deleted (`PROFILE_NOT_FOUND`), banned (`BANNED`, their Discord account's
   ban too), or under `[discord] required` no longer tied to a Discord account (`DISCORD_REQUIRED`: the bot unties
   those who leave the Discord server, are banned there or lose the Member role). A token it signed for that server,
   however old,
   proves the player sat there, so nobody can ask about a name they hold no token of; a privacy policy not yet
   accepted ends no seat. The server ends those sessions, and the lobby, which sees the seat dead at its next roster
   call, also gets the names with the ban list (in memory only, never stored as bans): it expels them and refuses the
   seat ticket they still hold, good for hours. A new seat (the Identity Provider gave a token, so they play), a
   check that finds them playing again, or the end of their last ticket lifts that. Nobody's seat ends when the
   Identity Provider can't be reached or has no seat check, nor when it says more than half the seats at once (and
   more than 5) are gone.
5. **If the Identity Provider is down,** seated players keep playing and tokens already issued still seat players
   until they expire. New sign-ins and friends wait.

## Discord links (`[discord]`)

Optional, off by default: an Identity Provider without `[discord]` keeps gamertag and PIN alone, exactly as before, and
so does every game server with its own accounts. It is there to keep cheaters out, not to make another network. With
links alone the Identity Provider never calls Discord; players may also sign in with Discord ("Sign in with Discord",
below), which is off until `oauth_client_id` is set.

- **Linking is a command in the network's Discord server.** The player types `/link gamertag pin` there (only they see
  the answer). The Discord bot checks the account is a member with the server's role (the one its rules give) and at
  least `min_account_age_days` old (7; a Discord id holds its creation time), then calls
  `POST /identity/v1/discord/link {"discordId", "name", "pin"}` with the link token. The Identity Provider checks the age
  again, that the Discord account is not banned, that neither already has a tie (before the PIN, so `/link` never says
  whether a PIN is right for a tied gamertag), and the PIN, and ties them: one gamertag per Discord account
  (`profiles.discord_id`, unique). Ten tries per Discord account per hour; wrong PINs count against the account and the
  gamertag (10 an hour), as sign-ins count them against the address.
- **Guessing PINs is banned.** A Discord account's first 3 wrong PINs are free; after each next one it waits twice as
  long (1 min, 2, 4, … up to an hour; `429 PIN_WAIT` with `retryAfter` seconds), and a wrong PIN's answer says
  `triesLeft`. The 20th wrong PIN within 48 hours bans that Discord account for good (`403 PIN_GUESSING_BANNED`; a
  name ban on `discord:<id>`, lifted with `admin unban discord:<id>`), and the bot bans it from the server. Without
  Discord too: an address that gets wrong PINs for 5 different gamertags within 24 hours is banned for the address-ban
  days. The counts are in memory, like the other limits; the bans are in the registry. A verified email is the Discord server's own setting
  (verification level), which Discord enforces before anyone takes part there.
- **A forgotten PIN is reset by the Discord account.** Whoever holds the Discord account a gamertag is tied to owns
  it, so no moderator is needed: the player types `/reset-pin gamertag` in the Discord server, and the bot calls
  `POST /identity/v1/discord/reset-pin {"discordId", "name"}`. The name must be the gamertag tied to that account
  (`409 GAMERTAG_MISMATCH` says which is, so a typo resets nothing); the answer `{"name", "pin"}` is shown to the
  player only, and only the new PIN's hash is kept. The old PIN stops working and its sign-ins end; its wrong tries
  no longer hold the new one back. One reset per Discord account every 30 minutes (`429 PIN_RESET_WAIT`,
  `retryAfter`). A gamertag not tied yet still needs the operator (`server admin reset-pin`).
- **A gamertag can be made in the Discord server, tied at once.** The bot's account wizard asks
  `GET /identity/v1/discord/account?discordId=` what to show a member: `name` (their gamertag, or null), `banned`, and as
  Unix seconds `createAfter`, `resetAfter`, `renameAfter` and `tieFrom` (null when they may now), and
  `deleteUntiedHours`. A member with no gamertag picks a name, and the bot calls `POST /identity/v1/discord/register {"discordId", "name"}`: the gamertag is
  registered already tied to that Discord account (`{"name", "pin"}`, the PIN shown to them only), so it plays at once;
  the player puts the gamertag and PIN in the mod. The same checks as a link apply (the account's age and bans, one
  gamertag per Discord account) and the name rules of any registration (`NAME_INVALID`, `NAME_REGISTERED`,
  `NAME_RESERVED`, a banned name). Ten tries an hour per Discord account.
- **A member deletes their gamertag in the Discord server.** `POST /identity/v1/discord/delete {"discordId", "name"}`,
  the name typed again (`409 GAMERTAG_MISMATCH` otherwise): the profile goes (the name is free, its friends, sign-ins and
  the reports it filed go with it). A banned gamertag or account is not deleted (`403 BANNED`). After a delete, and after
  any untie, that Discord account makes no new gamertag for 30 minutes (`429 CREATE_WAIT`, `retryAfter`), so names
  aren't collected by making and dropping them.
- **Untied gamertags don't last** (`delete_untied_after_hours`, 0 by default: they do). While `required = true`, a
  gamertag that no Discord account has had for that many hours is deleted, checked once a minute: one registered in the
  game and never tied, or one untied since (`profiles.untied_since`; for a database from before the column, counted from
  when this version first opened it). Reserved names stay; a name ban stays in its own table, so a banned name is still
  refused. The log names each deleted gamertag.
- **An account changes on the network's site alone** (`changes_on_site_only`, off by default; needs `required`). Games
  and launchers hold what signs their player in, and the same key could delete the account, rename it or sign out its other
  devices. With this on, all three are refused whoever asks (`403 SITE_ONLY`, before any PIN is looked at, with
  `changes_message` or a built-in text), except a device signing itself out. They are done through the calls that the link
  token opens, which the site and the bot make for the Discord account the gamertag is tied to:
  - `POST /identity/v1/discord/rename {"discordId", "name", "newName"}` (`name`: the gamertag as it is, typed again): as
    `PUT /players/me/name`, with the same answer, rules and refusals ("Renaming and deleting accounts");
  - `GET /identity/v1/discord/devices?discordId=`: `{"name", "devices": [{"id", "label", "created", "lastSeen", "games":
    [name]}], "games": [name]}`, where the account is signed in and the games each device started (the outer `games`: from a
    device signed in with the PIN, which has no key of its own);
  - `POST /identity/v1/discord/devices/remove {"discordId", "id"}` signs one out for good with its games; without `id`, all
    of them. `{"name", "removed"}`; `404 DEVICE_NOT_FOUND`. The PIN still signs in: `/discord/reset-pin` ends that too;
  - `POST /identity/v1/discord/delete`, above.

  Turn it on last: first this version, then a site that offers all of them, then the switch.
- **Leaving unties.** The bot calls `POST /identity/v1/discord/unlink {"discordId"}` when a member leaves, is banned or
  loses the role, and when the player types `/unlink`; that gamertag's sign-ins end at once, and within 30 s its seat on
  every server too (the seat check, "How a game server uses the Identity Provider"). After being away, the bot reads
  `GET /identity/v1/discord/links` and unties every account no longer in the server with the role.
- **In the game nothing changes:** gamertags are registered in the mod as before, and signed in with gamertag and PIN.
  While `required = true`, a sign-in (`POST /presence`) and an identity token (`POST /tokens`) need the gamertag tied:
  `403 DISCORD_REQUIRED`, whose message says to type `/link` in the Discord server (and its invite, `invite_url`),
  within the mods' 200 characters; `required_message` replaces that text (at most 200 characters). A game server with remote identity relays it as is, so released mods show it.
- **Bans follow the Discord account:** a name ban records the gamertag's Discord id (`bans.discord_id`); that account
  then ties no other gamertag, even after the banned profile is gone, until the ban is lifted. A gamertag whose Discord
  account is banned is refused even while not `required`. `server admin unlink-discord <name>` unties a gamertag.
- `required = false` is the grace period: links are taken and bans follow them, but untied gamertags still play.
  Switching it on is a restart.
- **Avatars in friends lists.** The bot sends Discord accounts' avatars, `POST /identity/v1/discord/avatars
  {"avatars": [{"discordId", "avatar"}]}` (at most 100 a call; `{"changed"}`), after a tie, when a member's avatar
  changes, and in its sweep. `avatar` is the user's avatar hash (`a_…` when animated), `<guild id>/<hash>` for an
  avatar set for that server only, or null for Discord's default. Only the hash is kept (`profiles.discord_avatar`),
  never a picture, and it goes when the gamertag is untied. Accounts with no gamertag are ignored. In
  `GET /friends`, each friend tied to Discord gets `avatarUrl`: a 64-pixel PNG on `https://cdn.discordapp.com/`
  (`/avatars/<id>/<hash>.png?size=64`, `/guilds/<guild>/users/<id>/avatars/<hash>.png?size=64`, or
  `/embed/avatars/<n>.png`), at most 143 characters. Requests carry none, and neither does `/friends/names` (game
  servers). A change wakes the long poll. The mod loads the picture from that address, with no bearer, and keeps it
  by its URL (mod-core: `SeatApiFriend.avatar_url`, kept only when it is that CDN or an address of the next point). A
  friend not tied has none: show initials. The signed-in player's own avatar comes at the top of the same answer as `myAvatarUrl` (its own key, so a
  friend's `avatarUrl` is never taken for it; mod-core `SeatApiFriends.my_avatar_url`), absent when not tied.
- **Pictures that name nobody.** Discord's addresses hold the player's Discord id, so a game signed in as an app (a play
  key) never gets one: each `avatarUrl` it is told, in the sign-in, `/friends` and `/players`, is
  `{public_url}/identity/v1/pictures/<32 hex digits>.png`. The name is random (`profiles.picture`), a new one whenever the
  picture or the Discord account changes. `GET` needs no token, always answers a PNG, and may be kept a day by whoever asked (`private, max-age=86400`);
  the Identity Provider loads it from Discord and holds it in memory alone, a day at most. `404 PICTURE_NOT_FOUND` for an old name,
  a gamertag that was untied, deleted or banned, and while Discord doesn't answer. Everybody else (games and launchers
  from before apps, which load from Discord's CDN alone) gets Discord's addresses until `own_pictures = true` gives ours to
  all. The site's calls (`/web/friends`, `/web/profile`) get both: `avatarUrl` by the same rule, and `pictureUrl`, ours.

The link token (`link_token_file`, 32+ characters) is the only secret: the bot has the same one. Without
`oauth_client_id`, the Identity Provider holds no Discord token or secret.

## Sign in with Discord (`[discord] oauth_*`)

A player makes or recovers their gamertag with one Discord login and types no PIN. The device that makes the gamertag
keeps its PIN, unseen (it signs in with every build of every game, and it is the account's fallback). Each device that
signs in later gets a key of its own. The mod sends either wherever a PIN goes, so seats, lobbies, friends and voice
see no difference. `GET /identity/v1/status` says `"discordSignIn":
true` when it is on.

1. **The game starts it.** `POST /identity/v1/discord/oauth/begin {"device"}` (what the game calls the device, for
   the device list; optional) answers `{"code", "shownCode", "url", "pollToken", "expiresIn": 600, "interval": 2}`.
   The game shows the code (`K7Q2-M9XD`) and a QR code of `url` (`{public_url}/link?code=…`), and opens `url` in the
   browser. Twenty starts per address per 10 minutes.
2. **The browser goes to Discord.** `GET /link?code=` sends it to Discord's authorize page (scopes `identify`, and
   `guilds.join` with a bot token) with a single-use `state`; `GET /link` alone is a box to type the code into (on a
   phone). Opening it again gives a new state, and the old one stops working.
3. **Back from Discord** (`GET /discord/callback`, the redirect to register in the developer portal): the code is
   exchanged and the user read, and the browser shows a confirmation page naming the Discord account and the code
   the game shows: *Sign in on the game showing this code?* That page is the guard against a link sent to someone
   else, since whoever confirms gives the game that began it their gamertag. Its form is a single-use POST
   (`/discord/confirm`) with every box of `oauth_agreement` to tick, under `oauth_agreement_intro`, the rules quoted in
   `oauth_rules` and a link to `oauth_rules_url`.
4. **Confirmed.** The Discord account must not be banned and must be `min_account_age_days` old. With
   `oauth_bot_token_file`, the player is added to `guild_id` with the roles of `oauth_join_roles` (the role the bot's
   role check wants, so the tie lasts); if that fails, the sign-in fails (`NOT_JOINED`). Then:
   - a Discord account with a gamertag gets a new device key for this device. Its other devices stay signed in.
   - one with none moves to `choose`, with a gamertag suggested from the Discord username (what a gamertag can't hold
     becomes `_`; `2`, `3`, … when taken).
5. **The game polls** `POST /identity/v1/discord/oauth/poll {"pollToken"}` every `interval` seconds. The answer is one of:
   - `waiting` or `confirming`;
   - `choose {"suggested", "discordName", "avatarUrl"}`;
   - `done {"name", "deviceKey", "avatarUrl", "created": false}`;
   - `failed {"code", "message"}`, where the code is `CANCELLED`, `BANNED`, `DISCORD_TOO_NEW`, `NOT_JOINED`,
     `DISCORD_UNREACHABLE` or `RATE_LIMITED`.

   `done` and `failed` come once; after them, or after 10 minutes, the answer is `404 SIGN_IN_NOT_FOUND`.
6. **At `choose`,** the player keeps or edits the name, and the game sends
   `POST /identity/v1/discord/oauth/finish {"pollToken", "name"}`. The answer is `done {"name", "pin", "avatarUrl",
   "created": true}`: the gamertag is registered and tied to that Discord account, and this device signs in with its
   PIN. A refused name keeps
   the sign-in at `choose`, with the errors of a registration (`NAME_INVALID`, `NAME_REGISTERED`, `NAME_RESERVED`,
   `BANNED`) and those of the bot's register (`CREATE_WAIT`, ten an hour per Discord account).

Nothing of Discord is kept past the request. The access token serves for the user and the join, then is dropped,
and no refresh token is asked for. What stays is what a link keeps: the Discord id and the avatar's hash. With
`oauth_agreement`, the gamertag also keeps the SHA-256 of the statements and when they were agreed to
(`profiles.rules_version`, `rules_at`), so a change of the rules can be told apart. The pages send no script, can't
be framed, and send no referrer. Every page is limited to 30 per address per 10 minutes, and ten sign-ins per Discord
account per hour.

**Devices.** A device key is `d.<8 hex>.<32 hex>`. Its 128 random bits are stored as a SHA-256 in `device_keys`, so
checking one costs no Argon2. A gamertag keeps up to 32 keys; one more drops the one unused the longest. A
signed-in player lists them with `GET /identity/v1/devices` (bearer), which answers `{"devices": [{"id", "label",
"created", "lastSeen", "current"}]}`, and signs one out for good with `DELETE /identity/v1/devices/{id}`: its key
stops working and its sign-ins end. A device key deletes the profile as the PIN does (unless accounts change on the site
alone, above). The keys go with the profile.

`oauth_client_secret_file` and `oauth_bot_token_file` hold the Discord application's secret and its own bot's token.
Use an application of its own for sign-in, not the links bot's. Its bot needs only Create Instant Invite, plus Manage
Roles with its role above those of `oauth_join_roles`, because Discord adds a member only with a bot of the
application the player authorized.

**Ties told to the server's bot.** With `oauth_events_channel` (a channel id; hidden from players, say), the
application's bot posts one line there each time a sign-in ties a gamertag: `npln tied <discord id> <gamertag> signin`
for a new player who picked one, `npln tied <discord id> <gamertag> link` for Link Discord. Nobody is pinged. The
server's own bot reads that channel and acts (Infinity's posts the #welcome card), trusting only lines from the
sign-in application's bot. A post that fails is logged and the tie stands. A sign-in of a gamertag tied already posts
nothing, and the bot's own `/link` and register post nothing (the bot knows those). The sign-in bot needs View Channel
and Send Messages there.

## Keys that only play

A PIN or a device key is the player: whoever holds one can do all the player can. A game needs far less. So a launcher that
signed its player in asks for a **play key**, and hands the games that one:

- `POST /identity/v1/play-keys {"game"?}` (the launcher's presence bearer): `201 {"id", "key", "game"}`, the key shown once.
  Without `game` it plays every game: that one goes in the account file the games of a computer share.
- It has the form of a device key (`d.<8 hex>.<32 hex>`) and goes wherever a PIN goes, so every released mod takes it
  unchanged. The sign-in's answer then has `"onlyPlays": true`, and in `"onlyGame"` the game it is for (null: every game),
  and `"keepsFriends": true` where it can't remove a friend.
- **It does what playing takes, one made for a game for that game alone:** signing in, tokens (each then names that game,
  so no other game's server takes one), friends and requests, invitations, what is being played, reports, and accepting the
  privacy policy (not with a key that the player gave an app on the site: there they accept it themselves).
- **It ends no friendship.** It says no to a request and takes its own back, but `DELETE /identity/v1/friends/{name}` of a friend is
  `403 KEY_LIMITED`: nobody could give the player a list back that a mod emptied. The player does it on the site, or in a launcher.
- **It does nothing to the account.** `403 KEY_LIMITED` for deleting or renaming it, who sees its friends, its devices, a
  play key of its own, or another game's tokens, invitations and activity. It ties no gamertag to a Discord account.
- **A launcher that its player signed in to on the site** ("Apps") has a play key itself, for every game, and never the
  player's own. That one removes friends too, as the launcher is where players see to them, but not while the launcher
  is paused. With it, it asks for a key for each game it starts, `game` named every time (`400 GAME_INVALID`) and
  registered here (`403 APP_UNKNOWN`), and gives the game that. So whatever runs inside a game, a mod from somewhere else too,
  holds a key that plays this game alone. Those keys are the launcher's: their tokens say so in `app`, they play nothing while
  it is paused, and they end when the player signs it out. It may end them itself, and has one for each game: a new one ends the
  one before. Like any game's, they get no token for what the network serves its launchers.
- **For something that nobody approved**, such as a console's patch that a player added by its own link, the launcher adds `"testing": true`. Then only that app's developer
  and its testers get a key, also once the app is public; everybody else `403 APP_TEST_ONLY`, and the patch plays without a sign-in. Anybody can write any app's id into
  a file: without the word, that file would get a key for the app from everyone who tries it.
- **It ends with what made it:** with the device that asked for it, or, asked for by a device signed in with the PIN, when
  the PIN changes. `GET /identity/v1/play-keys` lists them (`parent`: the launcher's key that made it), `DELETE /identity/v1/play-keys/{id}`
  ends one, and those it made; a game may end its own. A gamertag holds 8 for one game and 128 in all, and one more drops the
  one unused the longest. Those that a launcher made count apart, 128 for each launcher: they push out nobody else's.

`GET /identity/v1/invites/waiting` is for that launcher too: `{"invites": [{"from", "game", "gameName", "at"}]}`, who
invites the player to which game. It takes none of them, and says nothing of what they carry: the game does that. The
friends answer says when the latest came (`"invited"`), so `GET /identity/v1/friends?since=` answers as one comes. And
`GET /identity/v1/friends?accounts=1` gives each friend's account id as `uid`, for a game that knows its players by account.

A version of the Identity Provider from before play keys takes none of them (they are kept apart from the device keys), so
going back to one signs games out and gives nobody more than they had.

## Apps (`[apps]`)

Optional, off by default: without it, any game may use the network's accounts. With it, whoever brings a game registers it
first, as an **app**, on the network's own site. It needs sign-in with Discord, since an app belongs to a gamertag tied to one.

**What an app is.** An id (3 to 24 of `a-z 0-9`, never changed, the `game` its passes name), a name, a description, a square
picture, a contact, whether it has rooms and which servers it has (`none`, `listed`: those registered, `anyone`: whoever runs
one), the links to its source code, and its developer. `kind` is `game` or `launcher`: a launcher signs a player in to every
game and is played on nothing itself. A game's app also says what it is, `form`: a multiplayer `mod` for a game that is there
without it, or a whole `recomp` that has multiplayer built in. It has the number of its game on SteamGridDB (`steamgriddb`), from which the
site takes the game's cover, and up to 8 `authors`, each a name and a page if they have one: whoever made it, when that isn't the
developer alone.

**Its keys.** They are two things, and only one is a secret:

| Key | Where | What it is |
|---|---|---|
| `app_<id>_<24 hex digits>` | in every copy of the game | Public. It says which app asks, for a sign-in and for each pass. A new one can be made and the old one ended, once players have updated: the versions that have it then play online no more, while whoever signed in with one stays signed in for the next. |
| `secret_<id>_<43 characters>` | on one server | The seed (base64url) of the Ed25519 key that server signs with. Told once, when the server is registered. Only its public half is kept here, so nobody reads one out of the database. A server that has a key already registers its public half instead. A key belongs to one server of one app; another app that names the same public half gets nothing by it. |

**Its states.** `test` at once: its developer plays it, and up to `testers` players who opened its test link. An operator
approves it, once, and it is `public`. It can be `paused` by its developer, a moderator or an operator, and `banned` by an
operator, alone or with all its developer has. A pause or a ban has a reason, which its developer reads (with the role of who
did it, never the name), and can be appealed once within 30 days; whoever did it doesn't decide the appeal. An app whose
developer deleted their account is paused. A developer's ban is on their Discord account too, whatever gamertag that has next.
All of it is in the app's history, a table that takes no change and no deletion; a developer makes 300 changes a day at most.

**What players see of it.** Once it is public: the name, the description, the picture, the authors, the game and the source links
an operator last looked at. A change waits to be looked at (`"changedSince"`), and players see the old ones until then. No app takes a name that reads like that of a
public one, or of a game in `[games]`; the ids in `[games]` and `[game_aliases]` are the operators' to give.

**A sign-in to an app.** The game sends its key along: `POST discord/oauth/begin {"device", "appKey"}`. The `url` it gets is on
the site, `{site_url}/authorize?code=…`, where the player, signed in with Discord there, reads whose app it is and what it will
be able to do, and says yes or no (a new player picks a gamertag there too). Yes takes a Discord sign-in made at that moment: a
session of the site is not enough. When it was begun from another network than the one they are at (`"near": false`), the site
asks for the code the game shows, so that nobody says yes to a sign-in somebody else sent them. The poll then answers `done {"name",
"playKey", "avatarUrl", "created"}`: a key that plays this game alone ("Keys that only play"), never the player's own, and a
picture's address that doesn't hold their Discord id ("Pictures that name nobody"). The
player finds it on the site under their account and ends it there; a new PIN ends it too. Refused at the start: `403
APP_UNKNOWN`, `APP_KEY_ENDED`, `APP_PAUSED`, `APP_BANNED`; at the end, `failed` with `CANCELLED`, `APP_TEST_ONLY`, `BANNED` or
`DISCORD_TOO_NEW`. `GET status` names the site as `site`. A sign-in that names no app is from a mod made before them, and gets a
device's own key as it always did, until `unnamed_sign_in = false` (`403 APP_REQUIRED`); `GET admin/usage` counts them under
`withoutAppKey`.

**Passes.** `POST tokens` signs one for a game when its app is open and the player may play it, for an address that is
that app's: a registered server's, its records server's, a room's if it has rooms, and the player's own business with the
Identity Provider (`https://me.infinity.invalid`). If `servers` is `anyone`, any other address too, except where another public
app has its server or its records. Never the Identity Provider's own names or `site_url`. **A server still has to look at the
`game` of a pass itself** (`Claims::for_game`): a community server is known to nobody here, and a server that answers to several
addresses is registered by one. An address belongs to the first public app that enters it (`409 ADDRESS_TAKEN` for the next, also
when an operator approves one); nobody proves that it is theirs, so an operator can enter it for its owner, and end the
other's. A banned app holds none, and its ban ends (`409 ADDRESS_TAKEN` too) only when nobody else has what it had. This compares the
text, but for upper and lower case: the same server by another name, port or number is another address, whose passes are no
good at a server that takes its own address alone. Else `403` with `APP_UNKNOWN`, `APP_PAUSED`, `APP_BANNED`,
`APP_TEST_ONLY` or `SERVER_NOT_REGISTERED`, and a sentence the game can show. A pause puts nobody out of a match: passes run
out within minutes. `appKey` in the call, which a game sends when `POST presence` answered `"apps": true`, is the copy's own app
key: once that has ended, `403 APP_KEY_ENDED`. The app somebody signed in with counts as well: a paused launcher's players play
nothing with the key it got them.

Mods from before apps name no game: `unnamed_for` says for which servers they still get a pass (absent: all; `rooms`: the rooms
players host), and `GET admin/usage` counts them under `withoutGame`, so it is known when none is left. **As long as it is absent
an app that is paused or banned gets around it by naming no game**, and so does one that never registered: write the list as
soon as the released mods' servers are known. A launcher that its player signed in to on the site needs no place on it: what it
asks of the Identity Provider and of `site_url` itself is for no game, and always goes on. Launchers from before apps do, for
every address they ask a token for.

**What anybody may read.** `GET /identity/v1/apps` lists them: id, kind, state, rooms, servers and their public keys; for those
approved also the name, description, picture, developer and whether they are verified, records server, source links, servers' addresses,
`authors` (`[{"name", "link"}]`, the developer if they named nobody), a game's `form` and `steamgriddb`,
and `platforms`, where players can get something of it: `pc` ("Files for the PC") and `switch` ("Crossplay with a console").
`GET /identity/v1/apps/<id>/image` is the picture.

**What the site may do** is under `/identity/v1/site/*` (`identity::site` lists the calls), with a token of its own
(`site_token_file`) that opens nothing else. The site says who is signed in; the Identity Provider decides what they may do.
Operators are in this configuration, and moderators are who Discord says has `moderator_role`. Whoever changes an app, moderates
or lets an app play as them needs the access token of a Discord sign-in made at that moment (within the hour), which the Identity
Provider checks with Discord. So whoever stole the site's token reads what is there, and can sign players out of apps, put them
among an app's testers, write an appeal, or ask for an approval, pause and end a pause as the app's developer. They approve
nothing, change no app, get no key and play as nobody.

**The games a network has already.** `first_apps` names a file of them, so that turning `[apps]` on doesn't start with a form for
each. They are entered at start, as an operator would, all of them or none, and the log tells each one's app key. One whose id is
taken is left as it is, and the log says `LOOK` if it is somebody else's or was never approved. A mistake in the file is logged and
keeps nobody from playing; until it is mended only an operator makes an app (`503 APPS_NOT_READY`), so nobody else takes one of
those ids. Once they are in they change on the site, and the setting goes: an app in test that is deleted there would come back.

```toml
owner = "Dev"                                  # their developer: a gamertag tied to a Discord account

[[app]]
id = "starblazer"
name = "Star Blazer"
description = "Races for up to eight players."
contact = "dev@example.net"                    # or a link; players don't see it
rooms = false
servers = "listed"                             # none, listed or anyone
game_source = "https://git.example.net/game"
server_source = "https://git.example.net/server"
records = ""                                   # its records server, if it has one
form = "mod"                                   # or recomp: a whole one with multiplayer built in
steamgriddb = 1234                             # its game's number on SteamGridDB
authors = [{ name = "Dev", link = "https://dev.example" }]  # none: its developer
image = "starblazer.png"                       # beside this file
approved = true                                # false: in test

[[app.server]]                                 # a server that has its key already: the public half
name = "Europe"
address = "https://eu.starblazer.example"
public_key = "..."                             # as this server's log says it
```

## Crossplay with a console

An app can have crossplay with a console, for now `switch`. Its developer makes a **patch** for the console's own copy of the
game, puts it on any website and gives the site its link (`https`, on the usual port). An operator approves it. The console's app loads the list of all
patches and shows whoever has a game the apps that have one for it: nothing is built into that app. A launcher has none, and an
app has patches for 8 games at most.

**A patch** is one plain zip (stored or deflated; no password, comment, zip64 or second part) of at most 64 MB, also unpacked:

| In the zip | What it is |
|---|---|
| `patch.json` | Which game it is for, below. At most 16 KB |
| `patch.sig` | Its developer's signature, below |
| `exefs/subsdk0` to `exefs/subsdk9` | Its code. Nothing else of `exefs/`: that is the game's own |
| `romfs/…` | Files it needs. No programs (`.nro`, `.nrr`, `.nso`), and not `romfs/infinity/login.txt` or `romfs/infinity/server.txt` |
| `README.txt`, `LICENSE.txt` | Optional, not installed |

It installs 1 to 48 files in at most 16 folders, with `exefs` and `romfs` themselves counted, and with `login` or `servers` also `romfs/infinity`. A name has at most 122 characters of ASCII, without `\ : * ? " < > |`, no part of it
begins or ends with a space or ends with a dot, and no two differ by capitals alone: every reader and the console's file system take
such a name in one way. No file has the name of a folder, where `romfs/infinity/login.txt` and `romfs/infinity/server.txt` always count as files, whatever
`login` and `servers` say, and capitals make no difference: a card can't have both.

```json
{"infinity_patch": 1, "name": "Star Blazer", "version": "0.3.0", "game_id": "0123456789ABCDEF",
 "game_versions": ["4.0.1"], "login": true, "servers": "starblazer"}
```

`infinity_patch` is the format. `name` has at most 63 bytes in UTF-8, where an accented letter takes two. `version` is a semantic version without a `+`, at most 47 characters,
and higher each time. `game_id` is the game's 16 digits, not all of them zero; another number in another region needs another zip. `game_versions` are 1 to 8, each as
the console shows it, at most 16 characters of ASCII. `login`: it plays as the player (absent: no). `servers`: the
app's own id, for a patch that lets the player choose among the app's servers (absent: its server is built in). The site takes no other field.

**The server a player chose.** The console's app lists the servers of `servers` from the directory (Beholder: `GET /v2/<id>/listings`) and leaves the choice in
`romfs/infinity/server.txt`, which the patch reads once, when the game starts:

```text
v=1
address=https://eu.starblazer.example
name=Europe
#end
```

`address` is the listing's `endpoint` as it was announced, so it is also whom a pass is for. Without the file, or if it doesn't end in `#end`, the patch uses its built-in server. A patch sends
the key of `login.txt` to the Identity Provider alone, never to `address`, which gets a pass. So with `login` a player can choose only servers whose `identity` is this one.

`patch.sig` is text: an Ed25519 public key on the first line, and on the second its signature of the text below, both base64url
without padding. The text has a line for each file in the zip but `patch.sig`, with `patch.json` and without folders, sorted by the bytes of the
names. The hash is in small letters, two spaces follow it, and every line ends with a line feed, the last one too:

```text
infinity patch 1
<SHA-256 of the file>  <its name>
```

The site fetches the file, checks the signature and every checksum, and tells what it read. The Identity Provider takes that word
for it, checks everything else, and never fetches anything itself. **What an operator approves is that file, by its SHA-256.**
A reader refuses any other, so a changed file behind the same link reaches nobody. A new version has a new link and a higher
version; players keep the one before until it is approved. If it is signed with another key, the operator is told, and so they are
when a patch of another developer's app has the same key.

**Its states**: `waiting`; `approved`, or `refused` with a reason; `unsealed`, when it is approved on a network with a seal and
doesn't have it yet ("The seal"); `replaced` by the next version; and `withdrawn`, by its developer, a moderator or an operator, alone or with every version before it. Players read a moderator's or an operator's reason; a
developer's is for the app's history, since nobody looked at it. Turning crossplay off takes them all from the list, and nothing is lost by it.

**What a reader of the list checks**, before it installs anything:

1. The entry's `state` is `ok` and `patchFormat` is one it knows. A reader that is built with the network's public key also wants a good `seal`, always
   ("The seal"). It skips every other entry.
2. The download has exactly `size` bytes and the hash `sha256`. Otherwise it is another file: say so, install nothing.
3. The signature in the zip is good, and its key is `signer`. A patch that isn't signed is never one from the list.
4. `game_id`, `version`, `game_versions`, `login` and `servers` in `patch.json` are those of the entry. The version of the game on the console is one of them.
5. The rules for files above, as if nobody had looked before.
6. For an update: the key is that of the version that is installed, also when the new one is approved. Otherwise the player removes the old one first.
7. With `login`: it asks for a key for `app` alone and leaves that to the patch, never the player's own ("Keys that only play").

And for what is installed already, each time it reads the list: `withdrawn` with `scope` `version` and this zip's hash is for good: turn it off and
say why. `withdrawn` or `paused` with `scope` `app` can end, for its developer may turn crossplay on again: turn it off, say why, and offer it again
once the app is back. An app that isn't in the list at all says nothing. Without the list (no connection), what is installed stays as it is.
A patch that the player added by its own link isn't from the list. If its hash is one of a withdrawn version, tell them why, and leave it to them. With `login` it gets a key only as one
for testing ("Keys that only play"), for the app that its `servers` names.

A reader skips an entry that it doesn't know: one with another `state`, or without a field that is named here. Other kinds may follow.

**The list**: `GET /identity/v1/crossplay/switch`, for anybody, with an `ETag` and good for a minute.

```json
{"format": 1, "platform": "switch", "patches": [
  {"state": "ok", "app": "starblazer", "name": "Star Blazer", "about": "Races for up to eight players.",
   "developer": "Dev", "verified": true, "authors": [{"name": "Ann", "link": "https://github.com/ann"}], "picture": "<SHA-256>",
   "gameId": "0123456789ABCDEF", "gameVersions": ["4.0.1"], "version": "0.3.0", "patchFormat": 1,
   "url": "https://files.example.net/starblazer-0.3.0.zip", "size": 1048576, "sha256": "<of the zip>",
   "signer": "<public key>", "login": true, "servers": "starblazer", "approved": 1798070400, "seal": "<the network's>"},
  {"state": "withdrawn", "scope": "version", "app": "spaceracer", "name": "Space Racer", "gameId": "0123456789ABCDEF",
   "sha256": ["<of each version>"], "reason": "It breaks saved games."},
  {"state": "paused", "scope": "app", "app": "moonwalker", "name": "Moonwalker", "reason": "…"}
]}
```

- The apps come in the order in which each was first approved.
- `ok`: one entry per app and game, and only of public apps. `app` is the id to ask a key for (`POST play-keys {"game"}`, "Keys that only play")
  when `login` is true. `servers` is that id or `""`. `size` is the zip's as it is downloaded. Several apps can have the same `gameId`.
- `withdrawn` or `paused`: for whoever has it installed. With `scope` `version` it is about the zips in `sha256`; with `app`, about everything
  this app ever had there.
- Texts are plain, without line breaks, and at most 300 characters.
- The list may grow to 4 MB. A reader that gets a longer one tells the player that it needs an update, and reads none of it.
- `GET /identity/v1/crossplay/pictures/<picture>.png` is the app's picture, made anew here: 256 by 256, 8 bits, without anything else in the
  file, and always under 270 KB. `picture` is its SHA-256, and `""` if there is none.

**A verified developer** (`verified`) is one that an operator knows. It is set by hand, on a gamertag, and goes with a ban. It says who
somebody is, not that what they make is safe.

## Files for the PC

What an app has for the PC, such as a mod, takes the same way: its developer adds a version, an operator approves those very files, and
the launcher takes no others. The states, the higher version each time, who may do what, and what players read of a withdrawal are
those of a patch ("Crossplay with a console").

**A version** is a release on GitHub with a file for Windows, one for Linux, or both, and its `infinity.json`. The site reads there what GitHub tells of each
file (its size and SHA-256) and downloads only the last one. The Identity Provider takes that word for it and checks the rest:

- The release's tag is the version, with or without a `v` before it: a semantic version without a `+`. It goes up each time.
- A file is a `.zip`, `.7z` or `.rar` of at most 4 GB, which the launcher unpacks. A whole game for Linux can be an `.AppImage`. Its name has letters, digits, `.`, `-` and `_`.
  One file can be for both systems.
- A file that players had once never comes again in a later version, so none is good and withdrawn at the same time.
- **Two apps can have the same file**, such as a recomp that both name. So a `withdrawn` entry speaks for the players of its own `app`, by the hash: a developer can't take back what is
  somebody else's. When a moderator or an operator withdraws such a version, the app's history names the other apps that have the file, or name it as their recomp's: if the file was what was wrong, withdraw it there too.
  A mod that is withdrawn is withdrawn by its own files: its recomp's aren't in the entry.
- **A whole game that somebody else publishes** has no file for a system in the app's release: its `infinity.json` has no `mod`, and names that recomp's own
  files in `packages`, each with its SHA-256. The seal is about them through the hash of `infinity.json`. Several versions can name the same file, until a version
  with it is withdrawn while no good one names it.
- **`infinity.json`** is how the launcher knows the app: how it is set up and how it starts, so a game or a mod gets into its library without an update of the
  launcher. It is a JSON object of at most 128 KB. What is in it is the launcher's to define and to check. Which game an app belongs to isn't in it: that is `steamgriddb`, which its
  developer gives with the app. It is kept here whole, approved with the version, and can be the same in the next one.

If somebody puts another file into the release later, its hash is another one, and nobody gets it. An operator is told when another
developer's app has files of the same repository, but nothing here proves whose a repository is. They also read which other apps are for the same game, which is no fault. Whoever decides gets each file through the
site, which asks GitHub first whether the release still has it, and keeps the end back until the whole has the right hash.

**The list**: `GET /identity/v1/builds/pc`, for anybody, with an `ETag` and good for a minute.

```json
{"format": 1, "platform": "pc", "builds": [
  {"state": "ok", "app": "starblazer", "name": "Star Blazer", "about": "Races for up to eight players.",
   "developer": "Dev", "verified": true, "picture": "<SHA-256>", "version": "0.3.0",
   "form": "mod", "steamgriddb": 5269, "authors": [{"name": "Ann", "link": "https://github.com/ann"}],
   "repo": "dev/starblazer", "tag": "v0.3.0", "approved": 1798070400, "seal": "<the network's>", "files": [
     {"system": "windows-x64", "name": "starblazer-0.3.0-windows.zip", "size": 52428800, "sha256": "<of the file>"},
     {"system": "linux-x64", "name": "starblazer-0.3.0-linux.zip", "size": 62914560, "sha256": "<of the file>"},
     {"system": "manifest", "name": "infinity.json", "size": 2048, "sha256": "<of the file>"}]},
  {"state": "withdrawn", "scope": "version", "app": "spaceracer", "name": "Space Racer",
   "sha256": ["<of each file of each version>"], "reason": "It breaks saved games."},
  {"state": "paused", "scope": "app", "app": "moonwalker", "name": "Moonwalker", "reason": "…"}
]}
```

- A file is at `https://github.com/<repo>/releases/download/<tag>/<name>`. A reader uses it only with exactly this `size` and `sha256`,
  whatever GitHub says of it by then, and never takes a newer release by itself: the next version is the one that is listed. If the file
  isn't there any more, or is another one, it says so and leaves what is installed as it is.
- The apps come in the order in which each was first approved, whatever became of that version. Apps with the same `steamgriddb` are for the same game: a reader shows them together, and the player chooses.
- The file of the system `manifest` is the version's `infinity.json`. A reader gets it at `GET /identity/v1/builds/pc/<app>/<its SHA-256>.json`, where it stays while that version is on the
  list, and uses it only if it has that hash. Because the seal is about it too, nobody who only has the server can change how something is started. A `withdrawn` entry doesn't name it.
- An entry whose only file is `manifest` is a whole game that somebody else publishes: its files are those that `packages` in `infinity.json` names, and a `withdrawn` entry has their hashes.
- The site compares a new version with those that are there already, such as the folder of a mod. For that it reads `GET /identity/v1/site/builds`, with its token: the same
  apps in the same order, and also those that players don't get at the moment, because they come back in their old place.
- `form`, `steamgriddb` and `authors` are those of `GET /identity/v1/apps`. They are for show: the seal is not about them.
- A reader that is built with the network's public key takes only an entry whose `seal` is good (below): one with an empty, missing or bad seal is skipped.
- An entry with a system that a reader doesn't know is still good for the others, and the seal is about all of its files.
- What `keep` lists in the mod's own `mod.json` stays from the version before, over the files of the new one. So it is part of what is approved, and
  should name settings and saves, never code.
- It keeps the hash of what it installed. What a file says of its own version is its developer's word, and `withdrawn` goes by the hash.
- It ignores a field that it doesn't know: more will come. The links to an app's source code are in `GET /identity/v1/apps`.
- `withdrawn`, `paused` and `scope` mean the same as for a patch, and so do `picture`, the length of the texts and of the list, and the
  entries a reader doesn't know.

## The seal

An approval on the site is a row in a database, and whoever gets into that server could write one. So a network can want a second
yes, from a key that is on no server: `[apps] seal_key` is its public half. The launcher and the console's app are built with the same
public half and take no entry without its seal, whatever server sends it. Without `seal_key`, what is approved is on the lists at once,
with an empty `seal`.

**What is signed** is this text, with Ed25519. `seal` is the signature, in base64url without padding. Every line ends with a line feed, the
last one too:

```text
infinity seal 1
<platform>
<app>
<version>
<SHA-256>  <size>  <target>
```

The platform is `pc` or `switch`. There is a line for each file, sorted by its bytes, with two spaces between its parts. The size is in plain decimal digits. The
target is what the file is for: for the PC its system (`windows-x64`, `linux-x64`, and `manifest` for `infinity.json`), and a file for both has two lines; for a console the game, as in
`gameId`, so there is one line. Every other field is copied from the entry as it stands, in the same letters.

A reader makes the text from the entry itself. It refuses an id that isn't 3 to 24 of `a-z 0-9`, a version with more than 47 characters or anything but letters, digits, `.` and
`-`, a hash that isn't 64 small hexadecimal digits, and a target that isn't 1 to 24 letters, digits and `-`. So no field can pass for another line.

For whoever writes a reader: the public key `ToZRB4exjjEQv6InFciHK6BXNs_kEqNI2jwVNW_rX-A` (its private half is no secret, never use it) made the
seal `0zVZsxnkaMuPiOl-yvJYjIPtIas3YskmP7Hbg3d15MlFjW0dqV9_t1JRkNWY6EHaGgT2RhFBqJvuhx85da4RDQ` of

```text
infinity seal 1
pc
starblazer
1.2.0
0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a  2000  linux-x64
1111111111111111111111111111111111111111111111111111111111111111  1000  windows-x64
```

and, for a console, the seal `GmhmV0r-wUMpgPPQ3zkDApPtXTb7MgLEjJDK4c95FJkgZSlCEDuCfqzUliwXoczI-iUllSsa_WlUwpCtREFiCA` of

```text
infinity seal 1
switch
starblazer
0.8.0
d94eb9f79a2767e1c3807bd53373f9f7defbd7dcd84fff87fa4877c0700c72fa  612  0123456789ABCDEF
```

**How it is given.** An operator makes the key once, on their own computer: `identity-server seal new-key`. It is kept in a file that opens with a
passphrase, and shows its public half. That file needs a copy in another place: a launcher takes a new key only with an update of
its own. To change the key, first give players a launcher that knows both, then set `seal_key` to the new one and seal everything again: `identity-server seal` lists it all.
Players with an older launcher keep what they have and get nothing new until they update. After approving on the site they run

    identity-server seal --identity https://id.example.net

It shows what waits, looks in their Downloads folder (or `--files`) for the files they got from the site, says of each whether they have that very
one, asks about each version, and sends the seals. What was sealed is written down beside the key (`seal.log`), which belongs in the copy too. It takes more than a yes when a version's files aren't there, for then
nothing but the server says that these are the ones they looked at; when one of the files was sealed before as something else; and when a newer version was sealed already.
Until a version has its seal, players keep the one before.

- `GET /identity/v1/seals`, for anybody: `{"format": 1, "waiting": [{"platform", "app", "name", "developer", "verified", "version", "approved",
  "from", "files": [{"target", "size", "sha256"}]}]}`, of public apps that aren't banned. Also what was approved before there was a seal, or sealed by an earlier key: it is
  off the lists until it has a good one.
- `POST /identity/v1/seals {"platform", "app", "version", "seal"}`: `204`, or `400 SEAL_INVALID` for anything that isn't a good seal of a version
  that was approved here and isn't replaced or withdrawn; `404 APP_NOT_FOUND`; `429`. It takes no sign-in, since nobody without the key can make one.

**What it doesn't do.** Names, texts, pictures and links aren't signed; the hash says which bytes they lead to. Neither are `withdrawn` and `paused`, nor their reasons:
whoever has the server can hide or make up either, and can offer a sealed version that is no longer the newest, also one that was withdrawn. So a reader

- never goes from a version to an older one, also not when the newer one is said to be withdrawn: it remembers the highest version it installed of an app (on a console, of an app for each
  `gameId`, since each game's patch has versions of its own), and takes nothing below;
- keeps the last list it got, so that what was withdrawn stays so without a connection.

That leaves a player who never had the app: a server that was broken into can give them an old sealed version. And a program that fetches its own updates goes around all of
this: operators should approve none that does.

## Who still uses the old address

An Identity Provider that moved (`also_issuer`) counts, by day and in memory, how often each of its addresses is asked and
by which client: the first word of the `User-Agent`. No address, gamertag or account. `GET /identity/v1/admin/usage` (from
its own machine, with the stats token) answers `{"today": {address: {client: requests}}, "yesterday": {…}}`, and the log gets
each day's sum. The old address can go once nothing but strangers' scanners asks for it.

## Players' profiles (`/identity/v1/players/*`)

A launcher shows a player's profile from the Identity Provider itself, signed in as for the friends API (the presence
bearer; consent when the policy is enforced). `GET /players/me` and `GET /players/<gamertag>` answer `name`,
`avatarUrl`, `relation` (owner, friend, member), `online` and `playing` (the owner and their friends only; null for
anyone else, as presence is for friends), `friendsVisibility` and `friends` (null when the owner keeps them to
themselves; the owner's own list carries each friend's state and game). `PUT /players/me/friends-visibility
{"friendsVisibility": "everyone"|"members"|"me"}` sets who sees the list; it is the player's, kept with the profile
(default "members"), and a website reads and sets the same choice through `/web/profile` and `POST
/web/friends-visibility` (the bot's token, by Discord account). In the mod core: `seatapi_player` and
`seatapi_friends_visibility`. A game server that forwards its account routes to the Identity Provider forwards these
too. Leaderboards are not here: they are each game's.

## Renaming and deleting accounts

A gamertag can't be deleted on its own: a player renames it, or deletes the whole account.

- **Rename**: `PUT /players/me/name {"name"}` (signed in as above), once every 60 days. `GET /players/me` carries
  `nextRenameAt` (unix seconds; null: now). Answers `{"name", "previousName", "nextRenameAt"}` and ends the player's
  sign-ins: sign in again under the new name (the PIN and device keys move with it, and so do friends and the reports
  the account filed or that name it). 429 `RENAME_TOO_SOON` (with `nextRenameAt`), `NAME_INVALID`, `NAME_REGISTERED`,
  `NAME_RESERVED`, `BANNED`. With `[discord] changes_on_site_only` both are done on the site alone.
- **Delete** (`DELETE /profiles/<name>` with the PIN or a device key, or the bot's `POST /discord/delete`) puts the
  account away: friends, requests, device keys, the Discord tie, avatar and acceptances go; the account id, its names,
  its last Discord account, its bans and the reports by or about it stay, for moderation. Signing in to it then
  answers 403 `ACCOUNT_DELETED`. The account of an app's developer is deleted by the bot's route alone (409 `HAS_APPS` with a PIN or
  a key): its apps stop with it, and a change of an app always takes a fresh Discord sign-in. Signing in with the same Discord account and choosing a gamertag brings the same account
  back (its id and record; its old gamertag if still free).
- **Names given up** by a rename or a delete stay the account's for 60 days (`NAME_REGISTERED` for anyone else), then
  are free. Every one is kept in the account's history (`name_history`). Until then a renamed account signs in under the
  old name too (`POST /presence`), and the answer's `name` is the new one: a computer that has not heard of it hears.
- **Automatic**: an account unused past `[registry] expire_days` is put away the same way, its name free at once. A
  gamertag untied from Discord past `[discord] delete_untied_after_hours` is put away if it was ever tied (leaving the
  Discord server is no way out of a record) and erased only if it never was. Neither happens to the developer of
  a public app, whose players would lose it (your privacy policy should say so).

## Stats snapshots (`[snapshots]`)

A network with several game servers keeps their stats (ratings, best times) in one place: every 10 minutes each of
its own servers uploads a snapshot of what its game keeps, and the Identity Provider holds the latest one per game per
server. What it then shows (boards, records, profile stats) is read from those files.

- **Who may upload:** only the servers listed under `[[snapshots.server]]`, each with its own token (32+ characters)
  and the games it may send. Any other token is `401`; a game not listed for that server is `403 GAME_NOT_ALLOWED`. A
  community server that uses this Identity Provider for accounts gets no token: its stats stay on an Identity Provider
  of its own. Put the route behind your proxy for your servers' addresses too.
- **The call:** `PUT /identity/v1/snapshots/<game>`, `Authorization: Bearer <token>`, a JSON object as the body,
  `Content-Encoding: gzip` allowed. `201 {"server", "game", "bytes"}`. Which server sent it comes from the token alone.
- **Limits:** one upload per game per server per `min_interval_secs` (default 570, so a 10-minute job running a little
  early is still taken; sooner is `429` with `Retry-After`, and a restart keeps the gap from the kept file's time);
  `max_bytes` (default 5 MiB) after gzip is undone (`413`). A refused upload spends no gap.
- **Kept:** `<dir>/<game>/<server>.json`, replaced whole (written beside, then renamed). Servers' files are never mixed.
- What a snapshot holds is each game's own format; the Identity Provider checks only that it is a JSON object.
## Compatibility

- **Local identity is the default** and behaves exactly as today: the same `/seat/v1/profiles`, `/presence`,
  `/friends`, `/invites` and `/reports` routes, the same database. A self-hosted server changes nothing.
- **Released mods** (MKWMP 1.9.x) send a name and PIN to the seat server. A server with remote identity keeps those
  routes and forwards them to its Identity Provider (register, sign-in, friends), so released mods keep working on
  Infinity Official. The forwarding goes away once those mod versions are gone.
- **A server on another machine than its Identity Provider** forwards those released mods' calls from its own address,
  because the Identity Provider believes a forwarded player address only from its own machine. All its released-mod
  players then share one address's limits (5 registrations an hour). Mods that know Identity Providers call it
  directly and aren't affected.
- **The Beholder** already carries `identity` (InfinityMP/beholder f7f2af0, live).

## How the official MKWMP server moved (2026-12-10)

1. The Identity Provider started empty: the old accounts were not imported. The mods register a saved name again on their
   own (above); reserved names are made with `server admin register`.
   If accounts are ever imported, do it **once**, before the Identity Provider opens to players: the account ids are made
   the first time it opens the database, and a second import would give every player a new `uid`. The tables are those of
   a server with local identity; take the copy with SQLite's backup API (the WAL holds the most recent data).
2. The MKWMP server got `[identity]` and nothing else in its config changed. It kept its announce key
   (`beholder-ed25519.key`), so the Beholder refreshed the listing instead of adding a second one, and its `registry.db`,
   now used only for that server's own bans (the old accounts are still in it).
3. The StarFoxMP server started on remote identity from day one: no second registry, no name clashes.

## Building it, in order

1. **Split the code, nothing visible changes.** *Done.* A new crate `identity` takes `registry`, `names`, `presence`,
   `privacy`, friends, invitations and reports out of `seat`. The `seat` server embeds it for local identity, serving
   the same routes. Every existing test passes unchanged.
2. **The Identity Provider program:** *Done.* `identity-server serve [config/identity.toml]` (or `server identity`, in a game server's program, which then speaks to players under the
   game's name, tells the game's version and reads `<GAME>_LOG_REQUESTS`; its own program has `[identity] name`, its own version and `IDENTITY_LOG_REQUESTS`) serves under `/identity/v1`:
   - the accounts, as a seat server serves them under `/seat/v1`: `profiles`, `presence`, `privacy`, `friends`,
     `invites`, `reports` and their admin calls (`identity-server admin ...`);
   - `GET admin/stats` `{"registered", "online", "playing", "games": {id: {"playing", "initials"}}, "otherGames"}`:
     counts for a public status page, with one or two initials of each gamertag playing, never a name. Loopback only,
     with its own token (`[identity] stats_token_file`), which opens nothing else;
   - `PUT|DELETE presence/activity` `{"game", "server", "joinable"}`: what the player plays and where; friends see
     `"state": "playing"` with those three fields (a seat server serves it too), and `"gameName"` when the Identity
     Provider's `[games]` table names that game (`starfoxmp = "SpaceAnimalsMP"`): the operator's name, never the player's.
     A new game is named there, with no update of the other games' mods;
   - `POST tokens {"aud", "game", "appKey"}` (bearer: the launcher's presence token; `game` and `appKey` optional): an identity token for that
     server (`identity::token`, prefix `nplnid1`);
   - `GET|POST play-keys`, `DELETE play-keys/:id`: see "Keys that only play";
   - `GET apps`, `GET apps/:id/image`: the registered games, see "Apps";
   - `GET keys`: `{"issuer", "keys": [{"kid", "publicKey"}], "gameAliases"}`, what servers check tokens with;
   - `GET friends/names` (bearer: an identity token): `{"name", "uid", "friends": [...], "friendAccounts": [...]}`;
   - `POST seats/friends {"token", "among"}`: which of a server's players are friends;
   - `POST accounts/gone {"accounts": [uid, …]}` (at most 400; 60 a minute per address): `{"gone": [uid, …]}`, those no
     account has any more. Whoever keeps something about its players asks now and then, and deletes theirs too;
   - `POST seats/check {"aud", "tokens"}` (at most 32 tokens, all for `aud`; 30 a minute per address):
     `{"gone": [{"index", "name", "reason"}], "unread": [index]}`, see "How a game server uses the Identity Provider";
   - `GET status`: `{"kind": "identity", "name", "issuer", "version", "tokenTtlSecs", "privacy"}`, and `site` where games are
     registered.
3. **Remote identity in `seat`:** *Done* (`seat::remote`, `config/server.toml` `[identity]`).
   - `[identity] url` (the issuer) and `internal_url` (where the server calls it: `http://127.0.0.1:7999` on the same
     machine, so the Identity Provider's per-address limits see each player's address, which the server forwards).
     The server's audience is `[announce] endpoint`. Keys and the privacy policy are fetched at start, every 5
     minutes, and when a token names an unknown key (at most every 30 s).
   - `[identity] also_accept`: other addresses of this server whose tokens it takes too. A server that moves to another
     address lists the old one here while players still have it in their settings; it announces only its endpoint. List
     only addresses that are this server's: a token for an address someone else runs could be replayed here. An
     Identity Provider with `[token] audiences` needs both.
   - `[identity] also_issuer`: the Identity Provider's other public URLs, whose tokens the server takes too (same keys,
     another issuer name). To move an Identity Provider to a new URL: (1) every server gets `url` = the new one and
     `also_issuer` = the old one (it takes either; its status and announcement name the new one, which mods follow;
     mods from npln a566c7b on keep their saved accounts, `store.c` kSameIdp); (2) the Identity Provider gets
     `public_url` = the new one and its own `[identity] also_issuer` = the old one, so the tokens of players seated
     before the move still pass the seat check. (1) comes first: a server that knows only the old name refuses the
     Identity Provider once it signs as the new one. Keep both names served while
     older mods ask the old one.
   - `POST /seat/v1/sessions {"identityToken"}`; this server's bans still apply. A server with local identity answers
     400 `IDENTITY_LOCAL`.
   - Either body may carry `"modVersion"` (the mod's release, `seatapi_set_mod_version`). With a minimum (`[seats]
     min_mod_version`; `latest_mod_url`, a GitHub "latest release" URL read every 10 minutes: only the newest release
     plays online; the server's own release, when its program called `seat::modver::deny_mods_older_than_server`), an
     older mod, or one that sends none, is refused 403 `UPDATE_REQUIRED` (`allow_dev_mods`: "dev" is let in), and `GET
     /seat/v1/status` names the minimum as `minModVersion` (the mod's D6 check, `online/update.h`).
   - Friends: read with the token at the seat, and again (at most once a minute) when the mod brings a fresh one:
     `PUT /seat/v1/sessions/:id/identity {"identityToken"}` (bearer: the session key; 204; a token for another
     player is 401 `TOKEN_INVALID`). A route rather than a header: the mod's HTTP client sends no custom headers.
     The lobby roster gives them.
   - Released launchers: `{name, pin}` seats are signed in at the Identity Provider for a token (its refusals, such as
     `PIN_WRONG`, `BANNED` or `PRIVACY_REQUIRED`, are relayed); `/privacy` and the account routes
     (`identity::http::PUBLIC_PATHS`) are forwarded. Their seats' friends are read only at the seat: they send no
     fresh token.
   - `/seat/v1/status` has `"identity": "<url>"` and the Identity Provider's privacy version; the v2 announcement
     carries `identity`. The admin routes stay the server's own (its bans).
   - `server host --identity <url>` (or the product's `_IDENTITY` variable) sets this up for a self-hosted server;
     `--identity none` goes back to its own accounts. Tokens are addressed to `--endpoint` (by default
     `http://<public ip>:<seat port>`), so players must add the server by exactly that address: another host name, a LAN
     address or 127.0.0.1 gets 401 `TOKEN_INVALID`.
   - Not built: forwarding the lobby's bans to the Identity Provider (above).
4. **mod-core:** *Done* (the games call it next).
   - The server's identity comes with it: from its Beholder listing (when it names one: a v1 Beholder has no such
     field) and from its own status, which is authoritative both ways. Choosing a server writes server and
     identity (`ONLINE_IDENTITY_KEY`); `servers_on_selected(base, identity)` and `account_set_server(server,
     identity)` take both. The servers view shows each row's Identity Provider host and whether its accounts are
     the ones in use (`same_accounts`).
   - The **accounts address** (`seatapi_accounts_base`): the Identity Provider's base tagged `#identity`, or the
     server's own base. Every account call (register, sign-in, delete, consent, friends, presence, the policy) takes
     it unchanged; seatapi sends a tagged address's `/seat/v1/...` routes to `/identity/v1/...`.
     `online_core_accounts` and `OnlineSnapshot.accounts` give the one in use.
   - Profiles are kept per identity origin (`acct.<key>` of the accounts address): servers naming the same Identity
     Provider share one, with nothing asked again. A server that kept its own accounts and names an Identity
     Provider now carries its profile over the first time, and registers it there if the name is free.
   - A seat: `seatapi_join_account(server, accounts, name, pin)` (a token with `aud` the server, then
     `{identityToken}`; `{name, pin}` for a server with its own accounts); `seatapi_session_identity` brings a fresh
     token; `seatapi_activity` tells what the player plays.
5. **Deploy on one VM:** *Done*, one process each for the Identity Provider, every seat server and every lobby, and the
   Beholder beside them. Not built: `server host` able to set up all three.
