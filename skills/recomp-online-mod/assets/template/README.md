# __NAME__

Online multiplayer for __RUNTIME__, through the game's own menus: Infinity accounts, friends, and
community servers listed by Beholder. Part of [InfinityMP](https://github.com/InfinityMP).

## Play

1. Install __RUNTIME__ and set it up with your own copy of the game.
2. Download `__MOD_ID__-mod-<version>.zip` from [Releases](https://github.com/__REPO__/releases) and extract it into
   __RUNTIME__'s `mods` folder. Enable __NAME__ in the mods menu.
3. In the mod's menu, create your gamertag and choose a server.
4. Go online from the game's own menu.

The mod updates itself (Stable or Alpha channel).

## Host a server

    cp .env.example .env      # set __SERVER_ENV___PUBLIC_IP
    docker compose up -d --build

Or build `rust/` and run `server host --public-ip <your IP>`. `server host --help` lists every option.

## Build

    git submodule update --init
    python native/build_plugin.py --test
    python native/build_plugin.py --target all --package
    cargo build --release --manifest-path rust/Cargo.toml

Zig 0.15 builds the mod for Windows and Linux from one machine. The server is Rust on the shared
[NobodyPlaysLonelyNow](https://github.com/InfinityMP/NobodyPlaysLonelyNow) engine.

## Rules

- No game data in this repository: code only.
- Nothing here contacts the official servers of a platform or a game studio.
- Not affiliated with, endorsed by or connected to the game's platform holder, publisher or developer.

License: GNU AGPL, version 3 or later, with NobodyPlaysLonelyNow's additional terms (`npln/ADDITIONAL-TERMS.md`).
Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow. `NOTICE.md` says where the code comes from.
