-- Quarter Passed (~/.config/quarter-passed/init.lua)
-- Complete example configuration demonstrating setup, hooks, events, timers,
-- external integrations, and webhooks.

local qp = require("qp")

qp.setup({
    tick_interval = "15m",
    idle_timeout = "5m",
    rounding = "none", -- "none" | "nearest:5m" | "nearest:15m" | "up:15m" | "down:5m"
    http = {
        enabled = false,
        bind = "127.0.0.1:4715",
        token = false, -- set a string to require Authorization: Bearer <token>
        allow_remote = false,
    },
    before_timeout_ms = 500,
    handler_timeout_ms = 5000,
    load_timeout_ms = 2000,
})

-- Enrich and auto-tag entries before they start.
qp.before("entry.start", function(ctx)
    ctx.tags = ctx.tags or {}
    ctx.meta = ctx.meta or {}

    if ctx.project:match("^acme/") then
        local has_billable = false
        for _, t in ipairs(ctx.tags) do
            if t == "billable" then
                has_billable = true
                break
            end
        end
        if not has_billable then
            table.insert(ctx.tags, "billable")
        end
    end

    ctx.meta.host = qp.env.hostname
    ctx.meta.os = qp.env.os
    return ctx
end)

-- Notify every 4th 15-minute tick (~1 hour) while an entry is running.
local tick_count = 0
qp.on("timer.tick", function(ev)
    tick_count = tick_count + 1
    if tick_count % 4 == 0 and ev.payload and ev.payload.project then
        qp.notify("Quarter Passed", "Still tracking " .. ev.payload.project, {
            subtitle = "Hourly check-in",
        })
    end
end)

-- Log and notify when idle is detected.
qp.on("idle.detected", function(ev)
    local idle_secs = (ev.payload and ev.payload.idle_secs) or 0
    qp.log.info("Idle detected after " .. tostring(idle_secs) .. "s")
    qp.notify("Quarter Passed", "You have been idle; consider stopping or switching.")
end)

-- Bidirectional integration: switch project automatically on git checkout events
-- pushed via `qp emit ext.git.checkout --payload '{"project":"acme/api","branch":"feat/auth"}'`.
qp.on("ext.git.checkout", function(ev)
    local payload = ev.payload or {}
    if payload.project and payload.project ~= "" then
        qp.switch({
            project = payload.project,
            tags = { "git" },
            note = payload.branch and ("branch: " .. payload.branch) or nil,
        })
    end
end)

-- Auto-stop the active timer when the host goes to sleep.
qp.on("ext.system.sleep", function(_ev)
    if qp.current() ~= nil then
        qp.stop({ reason = "system-sleep" })
    end
end)

-- Run a shell helper and post an optional webhook when an entry stops.
qp.on("entry.stopped", function(ev)
    local entry = ev.payload and ev.payload.entry
    if not entry then
        return
    end

    local webhook_url = qp.env.get("QP_WEBHOOK_URL")
    if webhook_url and webhook_url ~= "" then
        qp.http.post(webhook_url, {
            event = ev.type,
            project = entry.project,
            started_at = entry.started_at,
            ended_at = entry.ended_at,
            tags = entry.tags,
        })
    end

    local hook_bin = qp.env.get("QP_POST_STOP_SCRIPT")
    if hook_bin and hook_bin ~= "" then
        qp.exec({ hook_bin, entry.project }, { timeout_ms = 5000 })
    end
end)

-- Periodic Lua timer: check in every 30 minutes and emit a custom heartbeat.
qp.timer.every("30m", function()
    local cur = qp.current()
    if cur ~= nil then
        qp.emit("custom.heartbeat", {
            project = cur.project,
            host = qp.env.hostname,
        })
    end
end)
