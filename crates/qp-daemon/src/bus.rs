// SPDX-License-Identifier: GPL-3.0-only

use std::collections::VecDeque;
use std::sync::Mutex;

use qp_core::protocol::EventEnvelope;
use tokio::sync::broadcast;

pub const BROADCAST_CAPACITY: usize = 512;
pub const RECENT_BUFFER_CAPACITY: usize = 200;

/// In-process pub/sub event bus backed by a tokio broadcast channel and a
/// bounded ring buffer of recent events.
pub struct EventBus {
    tx: broadcast::Sender<EventEnvelope>,
    recent: Mutex<VecDeque<EventEnvelope>>,
}

impl EventBus {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(BROADCAST_CAPACITY);
        Self {
            tx,
            recent: Mutex::new(VecDeque::with_capacity(RECENT_BUFFER_CAPACITY)),
        }
    }

    pub fn publish(&self, event: EventEnvelope) {
        if let Ok(mut buf) = self.recent.lock() {
            if buf.len() >= RECENT_BUFFER_CAPACITY {
                buf.pop_front();
            }
            buf.push_back(event.clone());
        }
        let _ = self.tx.send(event);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<EventEnvelope> {
        self.tx.subscribe()
    }

    /// Returns up to `limit` most recent events in chronological order.
    pub fn recent(&self, limit: usize) -> Vec<EventEnvelope> {
        if limit == 0 {
            return Vec::new();
        }
        let Ok(buf) = self.recent.lock() else {
            return Vec::new();
        };
        let skip = buf.len().saturating_sub(limit);
        buf.iter().skip(skip).cloned().collect()
    }
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ring_buffer_caps_at_200_and_returns_recent_in_order() {
        let bus = EventBus::new();
        for i in 0..250 {
            bus.publish(EventEnvelope::new(
                "ext.seq",
                "test",
                json!({ "seq": i }),
            ));
        }

        let all = bus.recent(500);
        assert_eq!(all.len(), RECENT_BUFFER_CAPACITY);
        assert_eq!(all.first().unwrap().payload["seq"], 50);
        assert_eq!(all.last().unwrap().payload["seq"], 249);

        let last_five = bus.recent(5);
        assert_eq!(last_five.len(), 5);
        assert_eq!(last_five[0].payload["seq"], 245);
        assert_eq!(last_five[4].payload["seq"], 249);
        assert!(bus.recent(0).is_empty());
    }

    #[tokio::test]
    async fn broadcast_delivers_published_events() {
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        bus.publish(EventEnvelope::new("entry.started", "daemon", json!({})));
        let ev = rx.recv().await.unwrap();
        assert_eq!(ev.event_type, "entry.started");
    }
}
