use serde::Serialize;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{broadcast, RwLock};

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", content = "payload")]
pub enum WsOut {
    #[serde(rename = "new")]
    New(serde_json::Value),
    #[serde(rename = "unread_count")]
    UnreadCount { count: i64 },
    #[serde(rename = "revoked")]
    Revoked { id: u64 },
    #[serde(rename = "pong")]
    Pong,
}

#[derive(Clone, Default)]
pub struct WsHub {
    inner: Arc<RwLock<HubInner>>,
}

#[derive(Default)]
struct HubInner {
    /// WP-RELEASE-FIX-2 (TEN-P1-3): channels are keyed by `(tenant_id, user_id)` so a
    /// notification event emitted in tenant A can never cross-deliver to a WebSocket
    /// session authenticated under tenant B.
    channels: HashMap<(i64, String), broadcast::Sender<String>>,
}

impl WsHub {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(RwLock::new(HubInner {
                channels: HashMap::new(),
            })),
        }
    }

    async fn channel(&self, tenant_id: i64, user_id: String) -> broadcast::Sender<String> {
        let key = (tenant_id, user_id);
        if let Some(t) = self.inner.read().await.channels.get(&key).cloned() {
            return t;
        }
        let mut w = self.inner.write().await;
        w.channels
            .entry(key)
            .or_insert_with(|| {
                let (tx, _) = broadcast::channel(64);
                tx
            })
            .clone()
    }

    pub async fn subscribe(&self, tenant_id: i64, user_id: String) -> broadcast::Receiver<String> {
        self.channel(tenant_id, user_id).await.subscribe()
    }

    pub async fn publish(&self, tenant_id: i64, user_id: String, out: WsOut) {
        let payload = serde_json::to_string(&out).unwrap_or_default();
        let tx = self.channel(tenant_id, user_id).await;
        let _ = tx.send(payload);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn ws_hub_isolates_same_user_id_across_tenants() {
        let hub = WsHub::new();
        let mut rx_t1 = hub.subscribe(1, "u-shared".into()).await;
        let mut rx_t2 = hub.subscribe(2, "u-shared".into()).await;

        hub.publish(1, "u-shared".into(), WsOut::Pong).await;

        assert!(rx_t1.try_recv().is_ok(), "tenant 1 subscriber must receive");
        assert!(
            rx_t2.try_recv().is_err(),
            "tenant 2 subscriber must NOT receive tenant 1 push"
        );
    }
}
