# Hafen

A small web page to manage self-hosted apps on a Windows PC. Its buttons run the usual `docker compose`, `git` and `tailscale` commands. It does not replace Docker.

## Needs

- Docker Desktop, Git and [Tailscale](https://tailscale.com/), all in `PATH`
- [Rust](https://rustup.rs/) to build it

## Setup

```powershell
cargo build --release
copy target\release\hafen.exe .
copy hafen.example.toml hafen.toml
.\hafen.exe password
.\hafen.exe
```

List your apps in `hafen.toml`, then open <http://127.0.0.1:4700>. Restart Hafen after changing the file.

| Setting | Meaning |
| --- | --- |
| `name` | Letters, digits, `-` and `_` |
| `folder` | Folder with the compose file, absolute or relative to `hafen.toml` |
| `port` | Port the app has on this PC |
| `https_port` | Port for its HTTPS address in the tailnet, one per app |

## Buttons

| Button | Runs |
| --- | --- |
| Start | `docker compose up -d` |
| Stop | `docker compose stop` |
| Restart | `docker compose up -d --force-recreate` |
| Update | `git pull --ff-only`, `docker compose build --pull`, `docker compose up -d` |
| HTTPS | `tailscale serve --bg --yes --https=<https_port> http://127.0.0.1:<port>`, or `off` |
| Credentials | Edits `.env`, then `docker compose up -d` |

Update stops at the first step that fails. Local changes are never discarded. Apps outside a git repo get `docker compose pull --ignore-buildable` instead of `git pull`.

Before `.env` is changed, the old one is copied to `backups` next to `hafen.toml`. The copies hold your secrets and are not cleaned up.

## Start with Windows

```powershell
.\hafen.exe autostart      # start hidden after login
.\hafen.exe autostart-off
.\hafen.exe background     # start hidden now
taskkill /im hafen.exe /f  # stop it
```

Messages go to `hafen.log`. Turn on "Start Docker Desktop when you sign in" in Docker Desktop too.

## Other devices

Hafen only listens on `127.0.0.1`. To reach it from your tailnet:

```powershell
tailscale serve --bg --https=443 http://127.0.0.1:4700
```

Browsers send cookies to every port of a machine, so apps served on this PC also receive the session cookie of Hafen. Only run apps you trust.
