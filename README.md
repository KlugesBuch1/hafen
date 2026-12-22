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

Put `target\release\hafen.exe` in a folder of its own and start it. Add your apps with "Add app". They are saved in `hafen.toml` next to `hafen.exe`, see [hafen.example.toml](hafen.example.toml). Changes to the file show up right away, only a new `port` needs a restart of Hafen.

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

"Start with Windows" is in the settings. Turn on "Start Docker Desktop when you sign in" in Docker Desktop too.

## Other devices

Hafen only listens on `127.0.0.1`. Set a password in the settings, then share it with your tailnet:

```powershell
tailscale serve --bg --https=443 http://127.0.0.1:4700
```

Other devices can do everything except adding apps and changing settings.

Browsers send cookies to every port of a machine, so apps served on this PC also receive the session cookie of Hafen. Only run apps you trust.
