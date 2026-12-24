Hard fork of https://github.com/Lighty-Launcher/LightyLauncherLib
Imported from commit c7790257ef7365722e8a19e7cb422ea062135ff5 (MIT, see LICENSE).
Upstream fixes are ported by hand.

Changes from upstream:
- Removed: mod and modpack sources, Azuriom, offline login, LightyUpdater, installing mods/configs.
- The game runs in its runtime folder, so installed copies of Minecraft can be shared.
- Login: an outage no longer discards the refresh token, `slow_down` is honoured, Xbox account errors are accurate.
