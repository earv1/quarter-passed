# Quarter Passed Lua API

Quarter Passed embeds a sandboxed Lua 5.4 runtime (`mlua`) for configuration, entry enrichment, event reactions, and timers.

Configuration lives at `~/.config/quarter-passed/init.lua` (or `--config <PATH>`). Validate any file without starting the daemon via:

```sh
qp config check --config examples/init.lua
```

You can access the API via the global `qp` table or `local qp = require("qp")`.

---

## Configuration: `qp.setup(opts)`

```lua
qp.setup({
    tick_interval = "15m",        -- duration string (> 0); default "15m"
    idle_timeout = "5m",          -- duration string (> 0), false, or "none"; default "5m"
    rounding = "none",            -- "none" | "nearest:<dur>" | "up:<dur>" | "down:<dur>"
    http = {
        enabled = false,          -- opt-in localhost HTTP/SSE bridge
        bind = "127.0.0.1:4715",  -- SocketAddr; non-loopback requires allow_remote = true
        token = false,            -- string or false; if set, requires Authorization: Bearer <token>
        allow_remote = false,     -- allow binding non-loopback addresses
    },
    before_timeout_ms = 500,      -- per-hook CPU/wall timeout for qp.before
    handler_timeout_ms = 5000,    -- per-handler timeout for qp.on and qp.timer
    load_timeout_ms = 2000,       -- timeout for loading init.lua
})
```

Duration strings accept units like `30s`, `5m`, `1h`, `15m`.

---

## Synchronous Hooks: `qp.before(hook, fn)`

`qp.before` intercepts mutations **before** they are persisted to SQLite.

Supported hooks:
- `"entry.start"` — `ctx` is `{ project, tags, note, started_at, meta }`
- `"entry.stop"` — `ctx` is `{ note, ended_at, reason }`
- `"entry.update"` — `ctx` is `{ id, patch }`

Return values from `fn(ctx)`:
- `return ctx` (table) — replace `ctx` with the modified table.
- `return nil` (or no return) — keep `ctx` unchanged.
- `return false, "reason"` — reject the operation with `"reason"`.

---

## Event Subscriptions: `qp.on(pattern, fn)`

Subscribes `fn(event)` to events matching `pattern` (glob syntax supporting `*`, e.g. `"entry.*"`, `"ext.git.*"`).

`event` table fields:
- `event.id` (`string`, ULID)
- `event.type` (`string`)
- `event.ts` (`string`, RFC 3339 UTC timestamp)
- `event.source` (`string`)
- `event.payload` (`table`, JSON-decoded event payload)

### Built-in Events

| Event | Description |
| --- | --- |
| `entry.started` | Time entry started |
| `entry.stopped` | Time entry stopped |
| `entry.updated` | Time entry edited |
| `entry.deleted` | Time entry deleted |
| `entry.switched` | Switched from previous entry to a new one |
| `timer.tick` | Periodic tick (`tick_interval`) while an entry is running |
| `idle.detected` | User idle exceeded `idle_timeout` |
| `idle.resumed` | Activity resumed after idle |
| `day.changed` | Local calendar day rolled over |
| `daemon.started` | Daemon finished booting |
| `daemon.stopping` | Daemon is shutting down |
| `config.reloaded` | `init.lua` hot-reloaded |
| `lua.error` | A Lua load/hook/action error occurred |

External events pushed via `qp emit`, socket `emit`, or HTTP `POST /events` are also dispatched to `qp.on(...)`.

---

## Commands (Asynchronous Side Effects)

Commands enqueue work onto the daemon's action worker so Lua handlers never block the event loop:

- `qp.start({ project = "acme/api", tags = { "dev" }, note = "...", meta = { ... }, auto_stop = false })`
- `qp.stop({ note = "...", reason = "..." })` (table is optional)
- `qp.switch({ project = "acme/web", tags = { ... }, note = "...", meta = { ... } })`
- `qp.emit(event_type, payload_table)`
- `qp.exec(argv, opts)` — spawns a subprocess without a shell:
  - `argv`: array of strings (`{ "/usr/bin/env", "echo", "hi" }`)
  - `opts` (optional): `{ cwd = "/path", env = { KEY = "VAL" }, timeout_ms = 10000 }`
- `qp.notify(title, body, opts)` — OS notification (`opts` optional: `{ subtitle = "..." }`)

### HTTP Client: `qp.http`

- `qp.http.request({ method = "POST", url = "...", headers = { ... }, json = tbl, body = "...", timeout_ms = 10000 })`
- `qp.http.post(url, body_or_table, opts)` (automatically sets `Content-Type: application/json` when `body_or_table` is a table)
- `qp.http.get(url, opts)`

### Logging: `qp.log`

- `qp.log.debug(msg)`
- `qp.log.info(msg)`
- `qp.log.warn(msg)`
- `qp.log.error(msg)`

---

## Read-Only Queries

- `qp.current()` — returns the currently running entry table or `nil`.
- `qp.query(filter)` — returns an array of entries matching `{ from, to, project, project_prefix, tag, running_only, limit }`.
- `qp.summary(opts)` — returns a summary report (`opts` accepts `EntryFilter` fields plus `by = "project" | "tag" | "day"` and `rounding = "..."`).

---

## Timers: `qp.timer`

- `qp.timer.every(duration_str, fn)` — repeating timer (returns timer ID).
- `qp.timer.after(duration_str, fn)` — one-shot timer (returns timer ID).

---

## Environment: `qp.env`

- `qp.env.hostname` — host name string
- `qp.env.os` — OS string (`"macos"`, `"linux"`, etc.)
- `qp.env.config_dir` — resolved config directory path
- `qp.env.data_dir` — resolved data directory path
- `qp.env.get(name)` — returns environment variable value or `nil`

---

## Sandbox & Timeout Guarantees

- `init.lua` runs in a restricted Lua 5.4 VM: dangerous standard library functions (`os.execute`, `os.exit`, `os.remove`, `os.rename`, `os.setlocale`, `io.*`, `loadfile`, `dofile`, `debug.*`) are removed.
- Every `load`, `before` hook, `on` handler, and `timer` callback executes under an instruction-hook deadline (`load_timeout_ms`, `before_timeout_ms`, `handler_timeout_ms`).
- Errors in `qp.on` or `qp.timer` are isolated: they emit a `lua.error` event (with recursion guard) and never crash the daemon.
- Subprocesses (`qp.exec`) and outbound HTTP (`qp.http`) run on a bounded background worker pool with per-action timeouts (`10s` default).
