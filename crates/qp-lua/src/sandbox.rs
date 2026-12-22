// SPDX-License-Identifier: GPL-3.0-only

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::time::{Duration, Instant};

use mlua::{HookTriggers, Lua, VmState};

pub const LUA_MEMORY_LIMIT_BYTES: usize = 64 * 1024 * 1024;
const HOOK_INSTRUCTION_INTERVAL: u32 = 10_000;

struct HookGuard<'a>(&'a Lua);

impl Drop for HookGuard<'_> {
    fn drop(&mut self) {
        self.0.remove_hook();
    }
}

pub fn configure_sandbox(lua: &Lua) -> Result<(), String> {
    lua.set_memory_limit(LUA_MEMORY_LIMIT_BYTES)
        .map_err(|e| format!("failed to set lua memory limit: {e}"))?;
    Ok(())
}

pub fn run_with_timeout<T, F>(lua: &Lua, timeout: Duration, f: F) -> Result<T, String>
where
    F: FnOnce() -> mlua::Result<T>,
{
    let deadline = Instant::now() + timeout;
    let timeout_ms = timeout.as_millis();

    lua.set_hook(
        HookTriggers::new().every_nth_instruction(HOOK_INSTRUCTION_INTERVAL),
        move |_lua, _debug| {
            if Instant::now() >= deadline {
                Err(mlua::Error::RuntimeError(format!(
                    "lua execution timed out after {timeout_ms}ms"
                )))
            } else {
                Ok(VmState::Continue)
            }
        },
    );
    let _guard = HookGuard(lua);

    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(val)) => Ok(val),
        Ok(Err(err)) => Err(err.to_string()),
        Err(payload) => {
            let msg = if let Some(s) = payload.downcast_ref::<&str>() {
                (*s).to_string()
            } else if let Some(s) = payload.downcast_ref::<String>() {
                s.clone()
            } else {
                "unknown panic".to_string()
            };
            Err(format!("lua panic: {msg}"))
        }
    }
}
