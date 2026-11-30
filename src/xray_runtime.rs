//! Per-node runtime that mirrors the panel user set into the local Xray sidecar.

use std::{
    collections::HashMap,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail};
use tokio::sync::Mutex;
use tracing::warn;
use uuid::Uuid;

use crate::{
    panel::{EncryptionSettings, NodeInfo, UserInfo},
    xray_api::{XrayApiConfig, XrayGrpcApi},
    xray_sync::{SyncRecord, UserSpec, XrayApi, XraySync},
};

pub struct XrayRuntime<A: XrayApi> {
    sync: XraySync<A>,
    records: Mutex<HashMap<Uuid, SyncRecord>>,
    bridge_port: u16,
    encryption: String,
    generation: AtomicU64,
}

impl XrayRuntime<XrayGrpcApi> {
    pub async fn connect(node: &NodeInfo) -> Result<Self> {
        let bridge = node
            .bridge_settings()
            .ok_or_else(|| anyhow!("xhttp node requires network_settings.bridge"))?;
        if bridge.port == 0 {
            bail!("network_settings.bridge.port is empty");
        }
        let settings = node.xray_settings().cloned().unwrap_or_default();
        let endpoint = if settings.api_endpoint.trim().is_empty() {
            "http://127.0.0.1:10085".to_owned()
        } else {
            settings.api_endpoint.trim().to_owned()
        };
        let inbound_tag = if settings.inbound_tag.trim().is_empty() {
            "xhttp-in".to_owned()
        } else {
            settings.inbound_tag.trim().to_owned()
        };
        let api = XrayGrpcApi::connect(XrayApiConfig {
            endpoint,
            inbound_tag,
            timeout: Duration::from_secs(5),
        })
        .await
        .context("connect xray api")?;
        let encryption = outbound_encryption(node)?;
        Ok(Self::new(api, bridge.port, encryption))
    }
}

impl<A: XrayApi> XrayRuntime<A> {
    pub fn new(api: A, bridge_port: u16, encryption: String) -> Self {
        Self {
            sync: XraySync::new(api),
            records: Mutex::new(HashMap::new()),
            bridge_port,
            encryption,
            generation: AtomicU64::new(0),
        }
    }

    pub async fn sync_users(&self, users: &[UserInfo]) -> Result<()> {
        let generation = self
            .generation
            .fetch_add(1, Ordering::Relaxed)
            .saturating_add(1);
        let mut wanted: HashMap<Uuid, i32> = HashMap::new();
        for user in users {
            let Ok(uuid) = Uuid::parse_str(&user.uuid) else {
                warn!(user = user.id, "skip xray sync for invalid user uuid");
                continue;
            };
            wanted.insert(uuid, user.id);
        }

        let mut records = self.records.lock().await;
        let stale: Vec<Uuid> = records
            .keys()
            .filter(|uuid| !wanted.contains_key(*uuid))
            .copied()
            .collect();
        for uuid in stale {
            if let Some(mut record) = records.remove(&uuid) {
                self.sync
                    .disable_user(&mut record)
                    .await
                    .with_context(|| format!("disable xray user {}", record.user_id))?;
            }
        }

        for (uuid, user_id) in wanted {
            let record = records
                .entry(uuid)
                .or_insert_with(|| SyncRecord::new(user_id));
            if record.user_id != user_id {
                self.sync
                    .disable_user(record)
                    .await
                    .with_context(|| format!("reset xray user {}", record.user_id))?;
                *record = SyncRecord::new(user_id);
            }
            let spec = UserSpec {
                user_id,
                uuid,
                bridge_port: self.bridge_port,
                encryption: self.encryption.clone(),
            };
            self.sync
                .ensure_user(record, &spec, generation)
                .await
                .with_context(|| format!("sync xray user {user_id}"))?;
        }
        Ok(())
    }

    pub async fn disable_all(&self) -> Result<()> {
        let mut records = self.records.lock().await;
        for (_, mut record) in records.drain() {
            self.sync
                .disable_user(&mut record)
                .await
                .with_context(|| format!("disable xray user {}", record.user_id))?;
        }
        Ok(())
    }
}

fn outbound_encryption(node: &NodeInfo) -> Result<String> {
    let encryption = node.encryption.as_deref().unwrap_or("").trim();
    if encryption.is_empty() || encryption == "none" {
        return Ok("none".to_owned());
    }
    if encryption != "mlkem768x25519plus" {
        bail!("unsupported xray outbound encryption {encryption:?}");
    }
    let settings = node
        .encryption_settings
        .as_ref()
        .ok_or_else(|| anyhow!("xray outbound encryption requires encryption_settings"))?;
    if settings.password.trim().is_empty() {
        bail!("xray outbound encryption requires encryption_settings.password");
    }
    Ok(encryption_string(encryption, settings))
}

fn encryption_string(encryption: &str, settings: &EncryptionSettings) -> String {
    let mode = if settings.mode.trim().is_empty() {
        "native"
    } else {
        settings.mode.trim()
    };
    let rtt = if settings.rtt.trim().is_empty() {
        "1rtt"
    } else {
        settings.rtt.trim()
    };
    format!("{encryption}.{mode}.{rtt}.{}", settings.password.trim())
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex as StdMutex};

    use crate::xray_sync::{SyncObject, SyncState};

    #[derive(Clone, Default)]
    struct FakeApi {
        calls: Arc<StdMutex<Vec<String>>>,
    }

    impl FakeApi {
        fn record(&self, call: String) {
            self.calls.lock().unwrap().push(call);
        }

        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl XrayApi for FakeApi {
        async fn add_outbound(
            &self,
            tag: &str,
            _uuid: Uuid,
            _bridge_port: u16,
            _encryption: &str,
        ) -> anyhow::Result<()> {
            self.record(format!("add-out:{tag}"));
            Ok(())
        }

        async fn remove_outbound(&self, tag: &str) -> anyhow::Result<()> {
            self.record(format!("remove-out:{tag}"));
            Ok(())
        }

        async fn add_routing(
            &self,
            tag: &str,
            email: &str,
            outbound_tag: &str,
        ) -> anyhow::Result<()> {
            self.record(format!("add-route:{tag}:{email}:{outbound_tag}"));
            Ok(())
        }

        async fn remove_routing(&self, tag: &str) -> anyhow::Result<()> {
            self.record(format!("remove-route:{tag}"));
            Ok(())
        }

        async fn add_inbound_user(&self, email: &str, _uuid: Uuid) -> anyhow::Result<()> {
            self.record(format!("add-user:{email}"));
            Ok(())
        }

        async fn remove_inbound_user(&self, email: &str) -> anyhow::Result<()> {
            self.record(format!("remove-user:{email}"));
            Ok(())
        }
    }

    fn user(id: i32, uuid: Uuid) -> UserInfo {
        UserInfo {
            id,
            uuid: uuid.to_string(),
            speed_limit: 0,
            device_limit: 0,
        }
    }

    #[tokio::test]
    async fn sync_adds_users_and_disables_missing() {
        let api = FakeApi::default();
        let runtime = XrayRuntime::new(api.clone(), 22010, "none".to_owned());
        let alpha = Uuid::from_u128(1);
        let beta = Uuid::from_u128(2);
        runtime
            .sync_users(&[user(1, alpha), user(2, beta)])
            .await
            .unwrap();
        {
            let records = runtime.records.lock().await;
            assert_eq!(records.len(), 2);
            assert_eq!(records[&alpha].state, SyncState::Active);
            assert!(records[&beta].inbound_user);
        }

        runtime.sync_users(&[user(1, alpha)]).await.unwrap();
        {
            let records = runtime.records.lock().await;
            assert_eq!(records.len(), 1);
            assert!(!records.contains_key(&beta));
        }
        let calls = api.calls();
        assert!(calls.contains(&"remove-user:user:2".to_owned()));
        assert!(calls.contains(&"remove-route:xhttp-route-2".to_owned()));
        assert!(calls.contains(&"remove-out:xhttp-out-2".to_owned()));
    }

    #[tokio::test]
    async fn user_id_change_rebuilds_tags() {
        let api = FakeApi::default();
        let runtime = XrayRuntime::new(api.clone(), 22010, "none".to_owned());
        let alpha = Uuid::from_u128(3);
        runtime.sync_users(&[user(1, alpha)]).await.unwrap();
        runtime.sync_users(&[user(2, alpha)]).await.unwrap();
        let records = runtime.records.lock().await;
        let record = records.get(&alpha).expect("record");
        assert_eq!(record.user_id, 2);
        assert_eq!(record.state, SyncState::Active);
        assert!(record.inbound_user);
        assert!(record.outbound);
        assert!(record.routing);
        drop(records);
        let calls = api.calls();
        assert!(calls.contains(&"remove-user:user:1".to_owned()));
        assert!(calls.contains(&"add-user:user:2".to_owned()));
    }

    #[tokio::test]
    async fn disable_all_clears_records() {
        let api = FakeApi::default();
        let runtime = XrayRuntime::new(api.clone(), 22010, "none".to_owned());
        runtime
            .sync_users(&[user(1, Uuid::from_u128(4))])
            .await
            .unwrap();
        runtime.disable_all().await.unwrap();
        assert!(runtime.records.lock().await.is_empty());
        assert!(api.calls().contains(&"remove-user:user:1".to_owned()));
    }

    #[test]
    fn encryption_string_matches_xray_format() {
        let mut settings = EncryptionSettings::default();
        settings.password = "PUB".to_owned();
        assert_eq!(
            encryption_string("mlkem768x25519plus", &settings),
            "mlkem768x25519plus.native.1rtt.PUB"
        );
        settings.mode = "xorpub".to_owned();
        settings.rtt = "0rtt".to_owned();
        assert_eq!(
            encryption_string("mlkem768x25519plus", &settings),
            "mlkem768x25519plus.xorpub.0rtt.PUB"
        );
    }

    #[test]
    fn sync_state_marks_objects() {
        let mut record = SyncRecord::new(7);
        record.begin_prepare(1).unwrap();
        record.mark_object(SyncObject::Outbound, true).unwrap();
        record.mark_object(SyncObject::Routing, true).unwrap();
        record.mark_object(SyncObject::InboundUser, true).unwrap();
        record.mark_active().unwrap();
        assert_eq!(record.state, SyncState::Active);
    }
}
