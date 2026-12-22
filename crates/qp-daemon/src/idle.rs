// SPDX-License-Identifier: GPL-3.0-only

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use qp_core::protocol::{events, EventEnvelope};
use serde_json::json;
use tokio::task::JoinHandle;

use crate::engine::DaemonEngine;

pub const DEFAULT_IDLE_POLL_INTERVAL: Duration = Duration::from_secs(10);
pub const SLEEP_GAP_THRESHOLD: Duration = Duration::from_secs(30);
pub const EXT_SYSTEM_WAKE: &str = "ext.system.wake";

/// Platform abstraction for querying user input idle duration.
pub trait IdleDetector: Send + Sync {
    fn idle_duration(&self) -> Option<Duration>;
}

/// Returns the platform-appropriate default [`IdleDetector`].
pub fn default_idle_detector() -> Arc<dyn IdleDetector> {
    #[cfg(target_os = "macos")]
    {
        Arc::new(MacOsIdleDetector)
    }
    #[cfg(target_os = "linux")]
    {
        Arc::new(LinuxIdleDetector)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        Arc::new(NoopIdleDetector)
    }
}

/// Deterministic mock [`IdleDetector`] backed by an `Arc<AtomicU64>` (idle milliseconds).
#[derive(Debug, Clone)]
pub struct MockIdleDetector {
    idle_ms: Arc<AtomicU64>,
}

impl MockIdleDetector {
    pub fn new(initial_idle_ms: u64) -> Self {
        Self {
            idle_ms: Arc::new(AtomicU64::new(initial_idle_ms)),
        }
    }

    pub fn from_atomic(idle_ms: Arc<AtomicU64>) -> Self {
        Self { idle_ms }
    }

    pub fn set_idle_ms(&self, ms: u64) {
        self.idle_ms.store(ms, Ordering::SeqCst);
    }

    pub fn set_idle(&self, duration: Duration) {
        let ms = u64::try_from(duration.as_millis()).unwrap_or(u64::MAX);
        self.set_idle_ms(ms);
    }

    pub fn idle_ms(&self) -> u64 {
        self.idle_ms.load(Ordering::SeqCst)
    }
}

impl IdleDetector for MockIdleDetector {
    fn idle_duration(&self) -> Option<Duration> {
        Some(Duration::from_millis(self.idle_ms.load(Ordering::SeqCst)))
    }
}

/// Fallback no-op detector for unsupported platforms.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopIdleDetector;

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
impl IdleDetector for NoopIdleDetector {
    fn idle_duration(&self) -> Option<Duration> {
        None
    }
}

/// macOS idle detector querying `IOHIDSystem`'s `HIDIdleTime` property via IOKit.
/// Requires no Accessibility permissions.
#[cfg(target_os = "macos")]
#[derive(Debug, Default, Clone, Copy)]
pub struct MacOsIdleDetector;

#[cfg(target_os = "macos")]
impl IdleDetector for MacOsIdleDetector {
    fn idle_duration(&self) -> Option<Duration> {
        macos_iokit::hid_idle_duration()
    }
}

#[cfg(target_os = "macos")]
mod macos_iokit {
    use std::ffi::c_void;
    use std::os::raw::c_char;
    use std::ptr;
    use std::time::Duration;

    type MachPort = u32;
    type IoObject = u32;
    type IoRegistryEntry = u32;
    type IoService = u32;
    type CfAllocatorRef = *const c_void;
    type CfDictionaryRef = *const c_void;
    type CfStringRef = *const c_void;
    type CfTypeRef = *const c_void;
    type CfTypeId = usize;
    type CfIndex = isize;
    type CfNumberType = isize;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CfRange {
        location: CfIndex,
        length: CfIndex,
    }

    const K_IO_MAIN_PORT_DEFAULT: MachPort = 0;
    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    const K_CF_NUMBER_SINT64_TYPE: CfNumberType = 4;

    #[link(name = "IOKit", kind = "framework")]
    extern "C" {
        fn IOServiceMatching(name: *const c_char) -> CfDictionaryRef;
        fn IOServiceGetMatchingService(
            main_port: MachPort,
            matching: CfDictionaryRef,
        ) -> IoService;
        fn IORegistryEntryCreateCFProperty(
            entry: IoRegistryEntry,
            key: CfStringRef,
            allocator: CfAllocatorRef,
            options: u32,
        ) -> CfTypeRef;
        fn IOObjectRelease(object: IoObject) -> i32;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFStringCreateWithCString(
            alloc: CfAllocatorRef,
            c_str: *const c_char,
            encoding: u32,
        ) -> CfStringRef;
        fn CFGetTypeID(cf: CfTypeRef) -> CfTypeId;
        fn CFNumberGetTypeID() -> CfTypeId;
        fn CFNumberGetValue(
            number: CfTypeRef,
            the_type: CfNumberType,
            value_ptr: *mut c_void,
        ) -> u8;
        fn CFDataGetTypeID() -> CfTypeId;
        fn CFDataGetLength(the_data: CfTypeRef) -> CfIndex;
        fn CFDataGetBytes(the_data: CfTypeRef, range: CfRange, buffer: *mut u8);
        fn CFRelease(cf: CfTypeRef);
    }

    pub(super) fn hid_idle_duration() -> Option<Duration> {
        // SAFETY: All IOKit/CoreFoundation objects acquired below are checked for null/0
        // and released before returning.
        unsafe {
            let matching = IOServiceMatching(c"IOHIDSystem".as_ptr());
            if matching.is_null() {
                return None;
            }
            // IOServiceGetMatchingService consumes one reference to `matching`.
            let service = IOServiceGetMatchingService(K_IO_MAIN_PORT_DEFAULT, matching);
            if service == 0 {
                return None;
            }

            let key = CFStringCreateWithCString(
                ptr::null(),
                c"HIDIdleTime".as_ptr(),
                K_CF_STRING_ENCODING_UTF8,
            );
            if key.is_null() {
                IOObjectRelease(service);
                return None;
            }

            let prop = IORegistryEntryCreateCFProperty(service, key, ptr::null(), 0);
            CFRelease(key);
            IOObjectRelease(service);

            if prop.is_null() {
                return None;
            }

            let type_id = CFGetTypeID(prop);
            let nanos: Option<u64> = if type_id == CFNumberGetTypeID() {
                let mut val: i64 = 0;
                let ok = CFNumberGetValue(
                    prop,
                    K_CF_NUMBER_SINT64_TYPE,
                    (&mut val as *mut i64).cast::<c_void>(),
                );
                if ok != 0 && val >= 0 {
                    Some(val as u64)
                } else {
                    None
                }
            } else if type_id == CFDataGetTypeID() {
                let len = CFDataGetLength(prop);
                if len >= 8 {
                    let mut bytes = [0u8; 8];
                    CFDataGetBytes(
                        prop,
                        CfRange {
                            location: 0,
                            length: 8,
                        },
                        bytes.as_mut_ptr(),
                    );
                    Some(u64::from_ne_bytes(bytes))
                } else {
                    None
                }
            } else {
                None
            };

            CFRelease(prop);
            nanos.map(Duration::from_nanos)
        }
    }
}

/// Linux idle detector probing `xprintidle` with a 500 ms timeout.
/// Returns `None` cleanly on headless or Wayland systems where `xprintidle` is unavailable.
#[cfg(target_os = "linux")]
#[derive(Debug, Default, Clone, Copy)]
pub struct LinuxIdleDetector;

#[cfg(target_os = "linux")]
impl IdleDetector for LinuxIdleDetector {
    fn idle_duration(&self) -> Option<Duration> {
        use std::io::Read;
        use std::process::{Command, Stdio};

        let mut child = Command::new("xprintidle")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;

        let deadline = Instant::now() + Duration::from_millis(500);
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    if !status.success() {
                        return None;
                    }
                    let mut out = String::new();
                    if let Some(mut stdout) = child.stdout.take() {
                        let _ = stdout.read_to_string(&mut out);
                    }
                    let ms = out.trim().parse::<u64>().ok()?;
                    return Some(Duration::from_millis(ms));
                }
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        return None;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
            }
        }
    }
}

/// Computes whether a wall-clock jump relative to monotonic elapsed time indicates
/// a system sleep/wake gap exceeding `threshold`. Returns `Some(sleep_secs)` if so.
pub fn detect_sleep_gap(
    last_wall: DateTime<Utc>,
    now_wall: DateTime<Utc>,
    mono_elapsed: Duration,
    threshold: Duration,
) -> Option<u64> {
    let wall_delta = now_wall.signed_duration_since(last_wall);
    let wall_ms = wall_delta.num_milliseconds();
    if wall_ms <= 0 {
        return None;
    }
    let wall_dur = Duration::from_millis(wall_ms as u64);
    let gap = wall_dur.checked_sub(mono_elapsed)?;
    if gap > threshold {
        Some(gap.as_secs())
    } else {
        None
    }
}

/// Spawns the background idle & portable sleep/wake gap monitor.
pub fn spawn_idle_monitor(
    engine: Arc<DaemonEngine>,
    detector: Arc<dyn IdleDetector>,
    poll_interval: Duration,
) -> JoinHandle<()> {
    let mut shutdown_rx = engine.subscribe_shutdown();
    let mut reload_rx = engine.subscribe_reload();

    tokio::spawn(async move {
        let mut is_idle = false;
        let mut last_idle_secs: u64 = 0;
        let mut idle_timeout = engine.active_config().idle_timeout;
        let mut last_wall_clock = Utc::now();
        let mut last_instant = Instant::now();

        loop {
            let sleep = tokio::time::sleep(poll_interval);
            tokio::pin!(sleep);

            tokio::select! {
                _ = shutdown_rx.recv() => break,
                res = reload_rx.recv() => {
                    match res {
                        Ok(update) => {
                            idle_timeout = update.config.idle_timeout;
                            if idle_timeout.is_none() {
                                is_idle = false;
                                last_idle_secs = 0;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            idle_timeout = engine.active_config().idle_timeout;
                            if idle_timeout.is_none() {
                                is_idle = false;
                                last_idle_secs = 0;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
                () = &mut sleep => {
                    let now_wall = Utc::now();
                    let now_mono = Instant::now();
                    let mono_elapsed = now_mono.saturating_duration_since(last_instant);

                    if let Some(sleep_secs) = detect_sleep_gap(
                        last_wall_clock,
                        now_wall,
                        mono_elapsed,
                        SLEEP_GAP_THRESHOLD,
                    ) {
                        let ev = EventEnvelope::new(
                            EXT_SYSTEM_WAKE,
                            "daemon",
                            json!({
                                "source": "daemon",
                                "sleep_secs": sleep_secs,
                            }),
                        );
                        engine.publish_and_dispatch(ev, 0);
                    }
                    last_wall_clock = now_wall;
                    last_instant = now_mono;

                    let Some(threshold) = idle_timeout else {
                        is_idle = false;
                        last_idle_secs = 0;
                        continue;
                    };

                    let det = Arc::clone(&detector);
                    let idle = tokio::task::spawn_blocking(move || det.idle_duration())
                        .await
                        .ok()
                        .flatten();

                    let Some(idle) = idle else {
                        continue;
                    };

                    if !is_idle && idle >= threshold {
                        is_idle = true;
                        let idle_secs = idle.as_secs();
                        last_idle_secs = idle_secs;
                        let entry = engine.current_entry().ok().flatten();
                        let ev = EventEnvelope::new(
                            events::IDLE_DETECTED,
                            "daemon",
                            json!({
                                "idle_secs": idle_secs,
                                "idle_mins": idle_secs / 60,
                                "entry": entry,
                            }),
                        );
                        engine.publish_and_dispatch(ev, 0);
                    } else if is_idle && idle >= threshold {
                        last_idle_secs = idle.as_secs();
                    } else if is_idle && idle < threshold {
                        is_idle = false;
                        let prev_idle_secs = last_idle_secs;
                        last_idle_secs = 0;
                        let entry = engine.current_entry().ok().flatten();
                        let ev = EventEnvelope::new(
                            events::IDLE_RESUMED,
                            "daemon",
                            json!({
                                "idle_secs": prev_idle_secs,
                                "entry": entry,
                            }),
                        );
                        engine.publish_and_dispatch(ev, 0);
                    }
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration as ChronoDuration;

    #[test]
    fn sleep_gap_detects_jump_above_threshold() {
        let t0 = Utc::now();
        let t1 = t0 + ChronoDuration::seconds(90);
        let mono = Duration::from_secs(10);
        assert_eq!(
            detect_sleep_gap(t0, t1, mono, SLEEP_GAP_THRESHOLD),
            Some(80)
        );
    }

    #[test]
    fn sleep_gap_ignores_normal_drift_and_backward_clock() {
        let t0 = Utc::now();
        let t1 = t0 + ChronoDuration::seconds(35);
        assert_eq!(
            detect_sleep_gap(t0, t1, Duration::from_secs(10), SLEEP_GAP_THRESHOLD),
            None
        );
        let backwards = t0 - ChronoDuration::seconds(120);
        assert_eq!(
            detect_sleep_gap(t0, backwards, Duration::from_secs(10), SLEEP_GAP_THRESHOLD),
            None
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_iokit_detector_does_not_crash() {
        let detector = MacOsIdleDetector;
        // On a Mac desktop this returns Some(duration); in headless environments it may return None.
        let _ = detector.idle_duration();
    }
}
