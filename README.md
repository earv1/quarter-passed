# Quarter Passed

A Lua-configurable, event-driven time tracking app.

> **Status:** Early planning / pre-alpha.

## Idea

**Quarter Passed** (`qp`) is a local-first time tracker designed to be scripted with Lua and wired into the rest of your environment:

- **Lua-native configuration & scripting** — configure rounding, intervals, auto-tagging, rules, and custom workflows in `~/.config/quarter-passed/init.lua`.
- **Bidirectional events** — emit real-time lifecycle and interval events (e.g. `entry.started`, `entry.stopped`, `timer.tick`, `idle.detected`) to status bars, webhooks, scripts, or other apps, and accept external events pushed in from your tools (git hooks, window managers, editors, automation).
- **Local-first & hackable** — fast CLI + background daemon with a clean socket/event protocol so any UI (CLI, TUI, menu bar, web) can plug in.

## License

Copyright (C) 2026 earv1

This program is free software: you can redistribute it and/or modify it under the terms of the GNU General Public License as published by the Free Software Foundation, either version 3 of the License, or (at your option) any later version.

See [LICENSE](LICENSE) for the full text.
