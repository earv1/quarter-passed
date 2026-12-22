<p align="center">
  <img src="assets/logo.svg" width="84" alt="Quarter Passed logo" />
</p>

# Quarter Passed

A local-first, Lua-configurable, event-driven time tracker (`qp`) with a background daemon, CLI, terminal UI, and native macOS menu bar app.

---

## Overview

- **Local-first SQLite storage** — fast, single-user storage with zero cloud dependencies.
- **Lua 5.4 scripting (`~/.config/quarter-passed/init.lua`)** — configure rounding, tick/idle intervals, `before` hooks to enrich or validate entries, `on` event handlers, periodic timers, subprocesses (`qp.exec`), notifications, and webhooks (`qp.http`).
- **Bidirectional event bus** — stream real-time events over Unix socket NDJSON or opt-in HTTP/SSE, and push external events in from git hooks, window managers, or editors.
- **Multiple interfaces** — `qp` CLI, interactive `qp tui`, and `QuarterPassed.app` for the macOS menu bar.

---

## Quick Start

### CLI & Daemon (macOS / Linux)

```sh
cargo install --path crates/qp-cli
qp config init
qp start acme/api -t dev -m "initial setup"
qp status
qp tui
```

### macOS Menu Bar App (`QuarterPassed.app`)

Build the standalone `.app` bundle (which embeds both `QuarterPassed` and `qp`):

```sh
./scripts/build-app.sh
open build/QuarterPassed.app
```

Pass `--universal` for a universal `arm64 + x86_64` build, or `--sign-identity "<ID>"` to sign with a specific certificate.

---

## CLI Cheatsheet

```sh
qp start <project> [-t <tag>...] [-m <note>] [--force]
qp stop [-m <note>] [--reason <reason>]
qp switch <project> [-t <tag>...] [-m <note>]
qp status [--format "{project} ({elapsed})"] [--json]
qp log [--today | --week | --project <p>] [--json]
qp edit <id> [--project <p>] [--note <note>]
qp delete <id>
qp report [--today | --week] [--by project|tag|day] [--rounding nearest:15m]
qp export --format csv|json
qp emit <event_type> [--payload '{"key":"val"}']
qp watch [--pattern "entry.*"]
qp reload
qp config check [--config path/to/init.lua]
qp service install | status | uninstall
qp tui
```

---

## TUI Keybindings (`qp tui`)

| Key | Action |
| --- | --- |
| `1` / `2` / `3` / `Tab` | Switch between Today, Summary, and Events tabs |
| `j` / `k` or `↑` / `↓` | Move selection |
| `n` | Start a new entry |
| `s` | Switch to a new project |
| `Space` | Stop running entry or resume selected entry |
| `Enter` / `e` | Resume or edit selected entry (Today tab) |
| `x` | Delete selected entry (with confirmation) |
| `/` | Filter entries / events (`Esc` to clear) |
| `d` / `w` / `m` | Day / Week / Month range (Summary tab) |
| `r` | Hot-reload `init.lua` |
| `?` | Toggle help overlay |
| `q` / `Ctrl-C` | Quit |

---

## macOS Menu Bar App

`QuarterPassed.app` lives in the macOS menu bar, bundles `qp` inside `Contents/MacOS/qp`, and connects over the local Unix socket:

- Displays the active project and live elapsed timer in the menu bar.
- Quick-start / switch input (`project #tag1 #tag2`), recent projects one-click switch, today's entries, and one-click `init.lua` open/reload.
- Supports Launch at Login (`SMAppService`).

---

## Bidirectional Integrations

Push external events into `qp` from git hooks, window managers, or scripts:

```sh
# Git post-checkout hook -> handled by qp.on("ext.git.checkout", ...) in init.lua
qp emit ext.git.checkout --payload '{"project":"acme/api","branch":"main"}'
```

Or enable the opt-in localhost HTTP/SSE bridge in `init.lua`:

```sh
curl -s http://127.0.0.1:4715/health
curl -N "http://127.0.0.1:4715/events?patterns=entry.*"
```

See [docs/lua-api.md](docs/lua-api.md), [docs/protocol.md](docs/protocol.md), and [examples/init.lua](examples/init.lua) for full details.

---

## License

Copyright (C) 2026 earv1

This program is free software: you can redistribute it and/or modify it under the terms of the GNU General Public License as published by the Free Software Foundation, either version 3 of the License, or (at your option) any later version.

See [LICENSE](LICENSE) for the full text.
