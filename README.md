# Hafen

A small Windows app to manage self-hosted apps. Its buttons run the usual `docker compose`, `git` and `tailscale` commands. It does not replace Docker.

Closing the window keeps Hafen in the tray. Quit it from there.

## Needs

- Docker Desktop, Git and [Tailscale](https://tailscale.com/), all in `PATH`
- The WebView2 runtime, already part of Windows 11 and an up to date Windows 10
- [Rust](https://rustup.rs/) to build it

## Setup

```powershell
cargo build --release
```

Put `target\release\hafen.exe` in a folder of its own and start it. Add your apps with "Add app", "Auto" fills in free ports. They are saved in `hafen.toml` next to `hafen.exe`, see [hafen.example.toml](hafen.example.toml). Changes to the file show up right away, only a new `port` needs a restart of Hafen.

| Setting | Meaning |
| --- | --- |
| `name` | Letters, digits, `-` and `_` |
| `folder` | Folder with the compose file, absolute or relative to `hafen.toml` |
| `windows_service` | Name of a Windows service, instead of `folder`, see below |
| `port` | Port the app has on this PC |
| `https_port` | Port for its HTTPS address in the tailnet, one per app |
| `override_file` | Written by Hafen if it had to change the port, see below |

## Ports

Hafen keeps the port from the compose file if it is free. Otherwise it changes the port without editing files that `git pull` updates:

- If the compose file reads the port from a variable, it is set in `.env`.
- If not, or if `.env` is part of the repo, a compose file in `overrides` next to `hafen.toml` replaces the ports of that service. It needs Docker Compose 2.24.4 or newer. Ports that an update adds to the same service later have to be added there too.

## Buttons

| Button | Runs |
| --- | --- |
| Start | `docker compose up -d` |
| Stop | `docker compose stop` |
| Restart | `docker compose up -d --force-recreate` |
| Update | `git pull --ff-only`, `docker compose build --pull`, `docker compose up -d` |
| HTTPS | `tailscale serve --bg --yes --https=<https_port> http://127.0.0.1:<port>`, or `off` |
| Public | `tailscale funnel --bg --yes --https=<https_port> http://127.0.0.1:<port>`, or `serve` again to take it back |
| Remove | Turns HTTPS off, `docker compose down`, then takes the app out of `hafen.toml` |
| Credentials | Edits `.env`, then `docker compose up -d` |

Update stops at the first step that fails. Local changes are never discarded. Apps outside a git repo get `docker compose pull --ignore-buildable` instead of `git pull`.

Remove keeps the folder, `.env` and all volumes. If a step fails, the app stays in the list.

RAM and CPU come from `docker stats`. 100 % CPU is one core. The total covers all running containers, also those Hafen does not manage.

Before `.env` is changed, the old one is copied to `backups` next to `hafen.toml`. The copies hold your secrets and are not cleaned up.

## Windows services

Apps that run as a Windows service, like Jellyfin from its installer, can be added too. Choose "Windows service" in "Add app" and enter the service name (`JellyfinServer`) and the port it listens on (8096). Hafen can't change that port.

HTTPS and Public work as for every other app. Start, Stop and Restart run `Start-Service`, `Stop-Service` and `Restart-Service`, for which Windows usually wants Hafen to run as administrator. Update, Logs, Credentials and the RAM display are only for compose apps. Remove leaves the service running.

Jellyfin needs `127.0.0.1` under "Known proxies" in its network settings. Otherwise it takes visitors from the internet for devices in your home network.

## Public apps

"Public" opens an app to the whole internet with Tailscale Funnel. It only works if `https_port` is 443, 8443 or 10000, so for three apps at most, and Funnel has to be allowed in your tailnet. Only use it for apps with their own login. Never make Hafen itself public.

## Start with Windows

"Start with Windows" is in the settings. Turn on "Start Docker Desktop when you sign in" in Docker Desktop too.

## Other devices

Each app shows its Tailscale and home network address. They work without the HTTPS switch, unless the compose file binds the port to `127.0.0.1`. The Tailscale address only works for devices in your tailnet.

Hafen only listens on `127.0.0.1`. Set a password in the settings, then share it with your tailnet:

```powershell
tailscale serve --bg --https=443 http://127.0.0.1:4700
```

Other devices can do everything except adding or removing apps, making them public and changing settings.

Browsers send cookies to every port of a machine, so apps served on this PC also receive the session cookie of Hafen. Only run apps you trust.
