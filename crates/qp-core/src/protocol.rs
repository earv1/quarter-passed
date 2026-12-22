// SPDX-License-Identifier: GPL-3.0-only

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use ulid::Ulid;

pub const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;

pub mod events {
    pub const ENTRY_STARTED: &str = "entry.started";
    pub const ENTRY_STOPPED: &str = "entry.stopped";
    pub const ENTRY_UPDATED: &str = "entry.updated";
    pub const ENTRY_DELETED: &str = "entry.deleted";
    pub const ENTRY_SWITCHED: &str = "entry.switched";
    pub const TIMER_TICK: &str = "timer.tick";
    pub const IDLE_DETECTED: &str = "idle.detected";
    pub const IDLE_RESUMED: &str = "idle.resumed";
    pub const DAY_CHANGED: &str = "day.changed";
    pub const DAEMON_STARTED: &str = "daemon.started";
    pub const DAEMON_STOPPING: &str = "daemon.stopping";
    pub const CONFIG_RELOADED: &str = "config.reloaded";
    pub const LUA_ERROR: &str = "lua.error";
    pub const SYSTEM_STARTED: &str = "system.started";
    pub const SYSTEM_PHASE_CHANGED: &str = "system.phase_changed";
    pub const SYSTEM_PHASE_ENDING: &str = "system.phase_ending";
    pub const SYSTEM_PHASE_COMPLETED: &str = "system.phase_completed";
    pub const SYSTEM_PAUSED: &str = "system.paused";
    pub const SYSTEM_RESUMED: &str = "system.resumed";
    pub const SYSTEM_STOPPED: &str = "system.stopped";
}

pub mod hooks {
    pub const ENTRY_START: &str = "entry.start";
    pub const ENTRY_STOP: &str = "entry.stop";
    pub const ENTRY_UPDATE: &str = "entry.update";
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventEnvelope {
    pub id: String,
    #[serde(rename = "type")]
    pub event_type: String,
    pub ts: DateTime<Utc>,
    pub source: String,
    #[serde(default)]
    pub payload: serde_json::Value,
}

impl EventEnvelope {
    pub fn new(
        event_type: impl Into<String>,
        source: impl Into<String>,
        payload: serde_json::Value,
    ) -> Self {
        Self {
            id: Ulid::new().to_string(),
            event_type: event_type.into(),
            ts: Utc::now(),
            source: source.into(),
            payload,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ClientFrame {
    Ping {
        #[serde(default)]
        id: Option<String>,
    },
    Rpc {
        #[serde(default)]
        id: Option<String>,
        method: String,
        #[serde(default)]
        params: serde_json::Value,
    },
    Subscribe {
        #[serde(default)]
        id: Option<String>,
        #[serde(default)]
        patterns: Vec<String>,
    },
    Emit {
        #[serde(default)]
        id: Option<String>,
        #[serde(rename = "type")]
        event_type: String,
        #[serde(default)]
        source: Option<String>,
        #[serde(default)]
        payload: serde_json::Value,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RpcErrorPayload {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ServerFrame {
    Pong {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        version: String,
    },
    Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        ok: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        result: Option<serde_json::Value>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<RpcErrorPayload>,
    },
    Subscribed {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        patterns: Vec<String>,
    },
    Event {
        event: EventEnvelope,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn client_frame_json_round_trip_with_and_without_id() {
        let frames = vec![
            ClientFrame::Ping { id: None },
            ClientFrame::Ping {
                id: Some("1".to_string()),
            },
            ClientFrame::Rpc {
                id: Some("rpc-1".to_string()),
                method: "entry.start".to_string(),
                params: json!({ "project": "acme/api" }),
            },
            ClientFrame::Rpc {
                id: None,
                method: "status".to_string(),
                params: serde_json::Value::Null,
            },
            ClientFrame::Subscribe {
                id: None,
                patterns: vec!["entry.*".to_string()],
            },
            ClientFrame::Emit {
                id: Some("e-1".to_string()),
                event_type: "ext.git.commit".to_string(),
                source: Some("git".to_string()),
                payload: json!({ "sha": "abc123" }),
            },
        ];

        for frame in frames {
            let s = serde_json::to_string(&frame).unwrap();
            let decoded: ClientFrame = serde_json::from_str(&s).unwrap();
            assert_eq!(decoded, frame);
        }

        let no_id: ClientFrame = serde_json::from_str(r#"{"op":"ping"}"#).unwrap();
        assert_eq!(no_id, ClientFrame::Ping { id: None });
    }

    #[test]
    fn server_frame_json_round_trip_with_and_without_id() {
        let event = EventEnvelope::new("entry.started", "daemon", json!({ "id": "123" }));
        let frames = vec![
            ServerFrame::Pong {
                id: None,
                version: "0.1.0".to_string(),
            },
            ServerFrame::Pong {
                id: Some("1".to_string()),
                version: "0.1.0".to_string(),
            },
            ServerFrame::Response {
                id: Some("r1".to_string()),
                ok: true,
                result: Some(json!({ "ok": true })),
                error: None,
            },
            ServerFrame::Response {
                id: None,
                ok: false,
                result: None,
                error: Some(RpcErrorPayload {
                    code: "not_running".to_string(),
                    message: "no timer running".to_string(),
                }),
            },
            ServerFrame::Subscribed {
                id: None,
                patterns: vec!["*".to_string()],
            },
            ServerFrame::Event { event },
        ];

        for frame in frames {
            let s = serde_json::to_string(&frame).unwrap();
            let decoded: ServerFrame = serde_json::from_str(&s).unwrap();
            assert_eq!(decoded, frame);
        }
    }
}
