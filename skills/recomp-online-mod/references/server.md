# Phase 5: the server

The server is the shared NPLN server program with two things of the game's own: its identity (`Product`) and its
rules (`lobby::GameRules`). Everything else comes unchanged: the seat server, Identity Provider client
and Beholder announce from `npln/rust/`, and the lobby, TLS and gRPC gateway, TURN, NAT probe and voice relay from
https://github.com/anarqz/npln-protocol.

## Workspace (`rust/`, from the template)

    rust/Cargo.toml            workspace: members rules, server; ../npln/rust/server; product and lobby from npln-protocol,
                               at the commit ../npln/rust/Cargo.toml names (move them together)
    rust/rules/src/lib.rs      PRODUCT and the GameRules impl
    rust/rules/tests/flow.rs   lobby::testkit tests of the game's flow
    rust/server/src/main.rs    npln_server::run(PRODUCT, Arc::new(Rules)).await

`Product { name, id, game, ticket_prefix, env_prefix, version: env!("CARGO_PKG_VERSION") }`:

- `id`: the mod id. Files go in `<id>-data`, and user ids come from `<id>-user/<gamertag>`.
- `game`: the game id at Beholder (`/v2/<game>/announce`) and in invitations.
- `ticket_prefix`: seat tickets start with it (`exmp1.`).
- `env_prefix`: `server host` reads `<PREFIX>_PUBLIC_IP`, `_NAME`, `_CAPACITY`, `_SEAT_BIND`, `_TURN_PORT`,
  `_IDENTITY`, `_ENDPOINT` and `_DATA`.

Keep the workspace `version` equal to `VERSION`.

## GameRules: add only what the game proves it needs

Every method has a "game adds nothing" default (`NoRules`). Read `rust/lobby/src/rules.rs` of npln-protocol: it documents each
method. Start empty. Run the game against the server with `traces_documents` returning true, read what the game
sends, and add rules one at a time, each with a `testkit` test.

| Need | Method |
| --- | --- |
| The tenant the game signs in to | `default_tenant` |
| The game keeps a shorter user id | `user_id` |
| Builds that must not meet | `build_of` |
| Lobby size | `capacity` |
| Modes this server runs; the default room mode | `supports_mode`, `default_room_mode` |
| Party lobby plus matchmaking lobby at once | `dual_sessions`, `side_session` |
| Different search configs that must meet | `queue` |
| Lobbies fill before a new one opens | `fills_lobbies`, `rejoin_window_secs` |
| The server assigns teams | `teams` |
| Who may write which document; the name field | `may_write`, `name_field` |
| What a status page calls a lobby; the map being played (`GET /seat/v1/lobbies`) | `lobby_kind`; `SessionRules::map` |
| Results, refereeing, stats | `session()` returning `SessionRules` (`on_write`, `on_leave`, `tick`, `in_event`) |

The tenant, mode strings, document names and user-id length are facts about the game. Get them from traces of the
game's requests. Keep the evidence in `research/`, and only the constants in code.

## Running it

    cargo build --release --manifest-path rust/Cargo.toml
    rust/target/release/server host --public-ip <public IPv4> --name "<Name> community" \
        --identity https://id.example.net --endpoint https://play.example.net \
        --beholder https://beholder.example.net

`host --beholder` refuses a non-public `--public-ip`. For the local listing, see `local-test.md` step 5: `--init-only`,
then `server seat` and `server lobby` on an edited copy of the config.

- `server host` makes keys, the lobby's certificate and `server.toml` in the data folder on the first run, and
  rewrites `server.toml` on every start from the flags and environment. Put lasting overrides in
  `server.local.toml`.
- `--identity`: trust that Identity Provider's tokens. They are audience-bound to `--endpoint`, which players must
  then use exactly.
- `--beholder`: announce there every 30 s (`POST /v2/<game>/announce`).
- Ports: seat 7000/tcp, lobby 8905/tcp (TLS), documents 8906/tcp, TURN 3478/udp (plus a relay range), voice
  8907/udp, NAT probe 10025/udp.
- Subcommands: `host`, `seat`, `lobby`, `identity`, `keygen [kid]`, and `admin ...`.

## Self-hosting files (template)

- `deploy/docker/Dockerfile`: `rust:1-bookworm` builds `-p <id>-server` from `rust/` and `npln/rust/`.
  The runtime image is `debian:bookworm-slim`, with a non-root user, `/data`, and
  `CMD ["server","host"]`.
- `compose.yaml`: service `server`, `network_mode: host` (the lobby must see players' real addresses), and a data
  volume. An optional `https` profile puts Caddy in front of the seat API.
- `.env.example`: `<PREFIX>_PUBLIC_IP` (required), `_NAME`, `_CAPACITY`, `_TURN_PORT`, `_DOMAIN`, `_SEAT_BIND`,
  `_IDENTITY`, `_ENDPOINT`. Never commit a filled `.env`.

## Tests

    cargo test --manifest-path rust/Cargo.toml
    cargo test --manifest-path npln/rust/Cargo.toml     # the shared server, when the submodule moved

`lobby::testkit` (feature `testkit`, a dev-dependency) is a game-like client. Write the game's real flow as a test:
sign in, create or search, join, write documents, finish a match, and leave.
