// SPDX-License-Identifier: GPL-3.0-only

pub const STARTER_INIT_LUA: &str = r#"-- Quarter Passed configuration (~/.config/quarter-passed/init.lua)
local qp = require("qp")
local systems = require("qp.systems")

qp.setup({
    tick_interval = "15m",
    idle_timeout = "5m",
    rounding = "none",
    http = {
        enabled = false,
        bind = "127.0.0.1:4715",
    },
})

-- Time system (built-in presets: "30-30", "pomodoro", "52-17", "ultradian", "90-20", "flowtime")
-- qp.system.use("30-30")

-- Example: guard or enrich entries before they start
-- qp.before("entry.start", function(ctx)
--     if ctx.project == "blocked" then
--         return { cancel = true, reason = "project is archived" }
--     end
--     return ctx
-- end)

-- Example: react to periodic 15-minute ticks
-- qp.on("timer.tick", function(ev)
--     qp.notify("Quarter Passed", "Still tracking: " .. (ev.payload.project or "none"))
-- end)

-- Example: react to external events emitted via `qp emit` or HTTP POST /events
-- qp.on("ext.git.checkout", function(ev)
--     if ev.payload and ev.payload.project then
--         qp.switch(ev.payload.project, { note = "git checkout" })
--     end
-- end)
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use qp_core::paths::QpPaths;
    use qp_lua::LuaRuntime;

    #[test]
    fn starter_lua_validates_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path().join("config");
        std::fs::create_dir_all(&config_dir).unwrap();
        let init_path = config_dir.join("init.lua");
        std::fs::write(&init_path, STARTER_INIT_LUA).unwrap();

        let paths = QpPaths {
            config_dir: config_dir.clone(),
            config_file: init_path.clone(),
            data_dir: dir.path().join("data"),
            db_file: dir.path().join("data").join("quarter-passed.db"),
            state_dir: dir.path().join("state"),
            socket_file: dir.path().join("state").join("qp.sock"),
            pid_file: dir.path().join("state").join("qp.pid"),
            log_file: dir.path().join("state").join("daemon.log"),
        };

        let cfg = LuaRuntime::validate_file(&init_path, &paths).unwrap();
        assert_eq!(cfg.tick_interval.as_secs(), 15 * 60);
        assert_eq!(cfg.idle_timeout.map(|d| d.as_secs()), Some(5 * 60));
    }
}
