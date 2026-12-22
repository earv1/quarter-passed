-- SPDX-License-Identifier: GPL-3.0-only
-- Bundled time systems module for Quarter Passed (`require("qp.systems")`).

local M = {}

local function pick_opt(opts, primary, alias, default_val)
    if opts[primary] ~= nil then
        return opts[primary]
    end
    if alias ~= nil and opts[alias] ~= nil then
        return opts[alias]
    end
    return default_val
end

local function is_valid_duration_value(val)
    if type(val) == "string" then
        return val:match("%S") ~= nil
    end
    if type(val) == "number" then
        return val > 0
    end
    return false
end

local function duration_to_secs(val, field_name)
    if type(val) == "number" then
        if val <= 0 then
            error(field_name .. " must be greater than 0")
        end
        return val
    end
    if type(val) ~= "string" then
        error(field_name .. " must be a duration string or positive number")
    end
    local trimmed = val:match("^%s*(.-)%s*$")
    if trimmed == "" then
        error(field_name .. " must not be empty")
    end
    local pos = 1
    local len = #trimmed
    local total_secs = 0
    while pos <= len do
        local num_str, unit, next_pos = trimmed:match("^(%d+)(%a+)()", pos)
        if not num_str then
            error("invalid duration '" .. val .. "' for " .. field_name)
        end
        local num = tonumber(num_str)
        local mult
        if unit == "ms" then
            mult = 0.001
        elseif unit == "s" then
            mult = 1
        elseif unit == "m" then
            mult = 60
        elseif unit == "h" then
            mult = 3600
        elseif unit == "d" then
            mult = 86400
        else
            error("unknown duration unit '" .. unit .. "' in '" .. val .. "'")
        end
        total_secs = total_secs + (num * mult)
        pos = next_pos
    end
    return total_secs
end

local function copy_common_fields(spec, opts, default_warn_before)
    spec.warn_before = pick_opt(opts, "warn_before", nil, default_warn_before)
    spec.auto_stop_entry_on_break = pick_opt(opts, "auto_stop_entry_on_break", "auto_stop", true)
    spec.auto_resume_entry_on_work = pick_opt(opts, "auto_resume_entry_on_work", "auto_resume", true)
    spec.auto_advance = pick_opt(opts, "auto_advance", nil, true)
    spec.on_phase_start = opts.on_phase_start
    spec.on_phase_ending = opts.on_phase_ending
    spec.on_phase_complete = opts.on_phase_complete
    return spec
end

function M.interval(opts)
    if type(opts) ~= "table" then
        error("systems.interval requires an options table")
    end
    local name = opts.name
    if type(name) ~= "string" or name:match("^%s*$") then
        error("systems.interval requires a non-empty 'name'")
    end
    local work = opts.work
    local rest = opts.rest
    if rest == nil then
        rest = opts.break_duration
    end
    if not is_valid_duration_value(work) then
        error("systems.interval requires a non-empty 'work' duration")
    end
    if not is_valid_duration_value(rest) then
        error("systems.interval requires a non-empty 'rest' (or 'break_duration') duration")
    end

    local spec = {
        name = name,
        description = opts.description,
        phases = {
            { name = "work", kind = "work", duration = work },
            { name = "break", kind = "break", duration = rest },
        },
    }
    return copy_common_fields(spec, opts, "1m")
end

local function merge_defaults(defaults, opts)
    local merged = {}
    for k, v in pairs(defaults) do
        merged[k] = v
    end
    if type(opts) == "table" then
        for k, v in pairs(opts) do
            merged[k] = v
        end
    elseif opts ~= nil then
        error("system preset options must be a table")
    end
    return merged
end

function M.thirty_thirty(opts)
    return M.interval(merge_defaults({
        name = "30-30",
        work = "30m",
        rest = "30m",
        warn_before = "1m",
        description = "30m work / 30m break cadence",
    }, opts))
end
M["30-30"] = M.thirty_thirty

function M.fifty_two_seventeen(opts)
    return M.interval(merge_defaults({
        name = "52-17",
        work = "52m",
        rest = "17m",
        warn_before = "1m",
        description = "52m focus / 17m rest (DeskTime cadence)",
    }, opts))
end
M["52-17"] = M.fifty_two_seventeen

function M.ultradian(opts)
    return M.interval(merge_defaults({
        name = "ultradian",
        work = "90m",
        rest = "20m",
        warn_before = "2m",
        description = "90m deep work / 20m ultradian recovery",
    }, opts))
end
M["90-20"] = M.ultradian

function M.pomodoro(opts)
    local cfg = merge_defaults({
        name = "pomodoro",
        work = "25m",
        short_break = "5m",
        long_break = "15m",
        rounds = 4,
        warn_before = "1m",
        description = "25m work / 5m short break, 15m long break every 4 rounds",
    }, opts)

    local rounds = math.floor(tonumber(cfg.rounds) or 0)
    if rounds < 1 then
        error("pomodoro 'rounds' must be >= 1")
    end
    local work = cfg.work
    local short_break = cfg.short_break
    local long_break = cfg.long_break

    local spec = {
        name = cfg.name,
        description = cfg.description,
        phases = {
            { name = "work", kind = "work", duration = work },
            { name = "short_break", kind = "break", duration = short_break },
            { name = "long_break", kind = "break", duration = long_break },
        },
        next_phase = function(state)
            if state == nil then
                return {
                    name = "work",
                    kind = "work",
                    duration = work,
                    round = 1,
                    next_phase = (rounds == 1) and "long_break" or "short_break",
                }
            end
            if state.kind == "work" then
                if state.round % rounds == 0 then
                    return {
                        name = "long_break",
                        kind = "break",
                        duration = long_break,
                        round = state.round,
                        next_phase = "work",
                    }
                else
                    return {
                        name = "short_break",
                        kind = "break",
                        duration = short_break,
                        round = state.round,
                        next_phase = "work",
                    }
                end
            else
                local next_round = state.round + 1
                return {
                    name = "work",
                    kind = "work",
                    duration = work,
                    round = next_round,
                    next_phase = (next_round % rounds == 0) and "long_break" or "short_break",
                }
            end
        end,
    }
    return copy_common_fields(spec, cfg, "1m")
end

function M.flowtime(opts)
    local cfg = merge_defaults({
        name = "flowtime",
        break_ratio = 0.2,
        min_break = "5m",
        max_break = "30m",
        warn_before = "1m",
        description = "Open-ended focus with proportional earned breaks",
    }, opts)

    local break_ratio = tonumber(cfg.break_ratio)
    if not break_ratio or break_ratio <= 0 then
        error("flowtime 'break_ratio' must be a positive number")
    end
    local min_break_secs = duration_to_secs(cfg.min_break, "min_break")
    local max_break_secs = duration_to_secs(cfg.max_break, "max_break")
    if max_break_secs < min_break_secs then
        error("flowtime 'max_break' must be >= 'min_break'")
    end
    local compute_break = cfg.compute_break
    if compute_break ~= nil and type(compute_break) ~= "function" then
        error("flowtime 'compute_break' must be a function")
    end

    local spec = {
        name = cfg.name,
        description = cfg.description,
        phases = {
            { name = "work", kind = "work", duration = nil },
            { name = "break", kind = "break", duration = cfg.min_break },
        },
        next_phase = function(state)
            if state == nil or state.kind == "break" then
                return {
                    name = "work",
                    kind = "work",
                    duration = nil,
                    round = state and (state.round + 1) or 1,
                    next_phase = "break",
                }
            end

            local worked = tonumber(state.worked_secs) or 0
            local break_dur
            if compute_break ~= nil then
                break_dur = compute_break(worked)
            else
                local earned = math.floor(worked * break_ratio)
                if earned < min_break_secs then
                    earned = min_break_secs
                end
                if earned > max_break_secs then
                    earned = max_break_secs
                end
                if earned < 1 then
                    earned = 1
                end
                break_dur = earned
            end

            return {
                name = "break",
                kind = "break",
                duration = break_dur,
                round = state.round,
                next_phase = "work",
            }
        end,
    }
    return copy_common_fields(spec, cfg, "1m")
end

function M.register_defaults()
    qp.system.define("30-30", M.thirty_thirty())
    qp.system.define("pomodoro", M.pomodoro())
    qp.system.define("52-17", M.fifty_two_seventeen())
    qp.system.define("ultradian", M.ultradian())
    qp.system.define("90-20", M.ultradian({ name = "90-20" }))
    qp.system.define("flowtime", M.flowtime())
end

return M
