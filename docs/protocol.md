# Quarter Passed Daemon Protocol

`qp` exposes two local transports:
1. **Unix domain socket** (default, always on) using newline-delimited JSON (**NDJSON**).
2. **HTTP + SSE bridge** (opt-in via `qp.setup({ http = { enabled = true, ... } })`).

---

## Unix Socket NDJSON Protocol

- Maximum frame size: `4 MiB` (`4 * 1024 * 1024` bytes), one JSON object per line (`\n`).
- Optional `id` field on any client frame is echoed back on the corresponding server response.

### Client Frames (`op`)

```json
{"op":"ping","id":"1"}
{"op":"rpc","id":"2","method":"status","params":{}}
{"op":"subscribe","id":"3","patterns":["entry.*","timer.tick"]}
{"op":"emit","id":"4","type":"ext.git.checkout","source":"git-hook","payload":{"project":"acme/api"}}
```

### Server Frames (`op`)

- **Pong**: `{"op":"pong","id":"1","version":"0.1.0"}`
- **Response**:
  - Success: `{"op":"response","id":"2","ok":true,"result":{...}}`
  - Error: `{"op":"response","id":"2","ok":false,"error":{"code":"...","message":"..."}}`
- **Subscribed**: `{"op":"subscribed","id":"3","patterns":["entry.*","timer.tick"]}`
- **Event**:
  ```json
  {
    "op": "event",
    "event": {
      "id": "01J...",
      "type": "entry.started",
      "ts": "2026-01-01T12:00:00Z",
      "source": "daemon",
      "payload": {}
    }
  }
  ```

### RPC Methods

| Method | Description |
| --- | --- |
| `ping` | Returns `{ "version": "..." }` |
| `status` | Returns current running entry, elapsed seconds, today total, HTTP bind, Lua status |
| `start` | Start a new entry (`project`, `tags`, `note`, `meta`, `started_at`, `auto_stop`) |
| `stop` | Stop the running entry (`note`, `ended_at`, `reason`) |
| `switch` | Stop any running entry and start a new one |
| `edit` | Edit an existing entry by `id` with `patch` |
| `delete` | Delete an entry by `id` |
| `log` | Query entries with `EntryFilter` (`from`, `to`, `project`, `project_prefix`, `tag`, `running_only`, `limit`) |
| `report` | Summarize entries (`filter`, `group_by`, `rounding`) |
| `export` | Export entries as `json` or `csv` |
| `recent_projects` | List recent project names (`limit`, default 10) |
| `recent_events` | List recent bus events (`limit`, default 50) |
| `snapshot` | Full UI snapshot (status, today entries, recent projects, recent events, Lua status) |
| `reload` | Hot-reload `init.lua` |
| `shutdown` | Request graceful daemon shutdown |

---

## Opt-In HTTP / SSE Bridge

Disabled by default. Enable in `init.lua`:

```lua
qp.setup({
    http = {
        enabled = true,
        bind = "127.0.0.1:4715",
        token = "replace-with-secret", -- optional; recommended if allow_remote = true
        allow_remote = false,
    },
})
```

Non-loopback binds are refused unless `allow_remote = true`. When `token` is set, `/rpc` and `/events` require `Authorization: Bearer <token>`.

### Endpoints

- `GET /health` (unauthenticated)
  - Returns `200 OK`: `{"ok":true,"version":"0.1.0"}`
- `POST /rpc`
  - Request body: `{"method":"status","params":{}}`
  - Returns `200 OK`: `{"ok":true,"result":{...}}` or error status with `{"ok":false,"error":{"code":"...","message":"..."}}`
- `POST /events`
  - Request body: `{"type":"ext.custom","source":"webhook","payload":{...}}`
  - Publishes the event onto the daemon event bus and dispatches matching `qp.on` handlers.
- `GET /events?patterns=entry.*,timer.tick`
  - Server-Sent Events (SSE) stream of matching `EventEnvelope` JSON objects (15s keepalive).
