# Echo Launcher

A Minecraft: Java Edition launcher for events: sign in, enter a code, play. In development.

- `launcher`: the desktop app (Rust, GPUI) for Windows and Linux
- `server`: events, codes, and the files Modrinth and CurseForge do not host
- `shared`: the pack format and the messages between the two
- `vendor/lighty`: our fork of LightyLauncherLib (MIT), which installs and starts Minecraft

## Build

On Debian: `sudo apt install libfontconfig-dev libxkbcommon-x11-dev`, then `cargo run -p echo-launcher`.
To check the Windows code from Linux: `cargo xwin test --no-run --target x86_64-pc-windows-msvc -p echo-launcher`. That build draws nothing: only Windows compiles the shaders.

To release for Windows, raise the version in `launcher/Cargo.toml` and push the tag, such as `v0.2.0`. GitHub builds the installer into a draft release. Installed launchers update once you publish it.

Every push is tested on Linux and Windows. Dokploy deploys the server from `main`.

In release builds, `launcher.log` in the data folder says what went wrong.
Tests: `cargo test`.

## Run the server

`docker build -f server/Dockerfile -t echo-server .`, with `/data` on a persistent volume, port 8080 behind an HTTPS proxy.

- `ECHO_PUBLIC_URL` (required): the public address, such as `https://echolauncher.fluff.games`
- `R2_ENDPOINT`, `R2_BUCKET`, `R2_ACCESS_KEY_ID`, `R2_SECRET_ACCESS_KEY` (required): the private Cloudflare R2 bucket for
  personal files. Launchers use it directly, through links the server signs. `echo-server check-storage` tests it
- `CURSEFORGE_API_KEY`: without it, CurseForge mods are uploaded like personal files
- `ECHO_ADDRESS_HEADER`: the header giving the visitor's address, for the rate limits: `CF-Connecting-IP` behind Cloudflare
  (the default in `docker-compose.yml`), `X-Forwarded-For` behind another proxy
- `ECHO_EVENT_QUOTA_MB`: personal files per event, 2048 by default

Choose who may create events with `echo-server allow <Minecraft name>`, `disallow` and `allowed`, inside the container.

## License

All Rights Reserved, see [LICENSE](LICENSE). `vendor/lighty` keeps its MIT license.

NOT AN OFFICIAL MINECRAFT PRODUCT. NOT APPROVED BY OR ASSOCIATED WITH MOJANG OR MICROSOFT.
