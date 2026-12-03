//! Per-node runtime that mirrors the panel user set into the local Xray sidecar.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail};
use futures::stream::{self, StreamExt};
use tokio::sync::Mutex;
use tracing::warn;
use uuid::Uuid;

use crate::{
    panel::{EncryptionSettings, NodeInfo, UserInfo},
    xray_api::{XrayApiConfig, XrayGrpcApi},
    xray_sync::{SyncRecord, SyncState, UserSpec, XrayApi, XraySync},
};

/// Maximum concurrent Xray control-plane RPC chains (one user = 3–6 calls).
const SYNC_CONCURRENCY: usize = 32;

pub struct XrayRuntime<A: XrayApi> {
    sync: XraySync<A>,
    records: Mutex<HashMap<Uuid, SyncRecord>>,
    wanted_users: Mutex<Arc<HashMap<Uuid, i32>>>,
    bridge_port: u16,
    encryption: String,
    inbound_tag: String,
    generation: AtomicU64,
    /// Serializes whole sync passes (poll sync vs shutdown `disable_all`); the
    /// records map itself is only locked for short diff/commit sections.
    sync_lock: tokio::sync::Mutex<()>,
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
            inbound_tag: inbound_tag.clone(),
            timeout: Duration::from_secs(5),
        })
        .await
        .context("connect xray api")?;
        let encryption = outbound_encryption(node)?;
        Ok(Self::new(api, bridge.port, encryption, inbound_tag))
    }
}

impl<A: XrayApi> XrayRuntime<A> {
    pub fn new(api: A, bridge_port: u16, encryption: String, inbound_tag: String) -> Self {
        Self {
            sync: XraySync::new(api),
            records: Mutex::new(HashMap::new()),
            wanted_users: Mutex::new(Arc::new(HashMap::new())),
            bridge_port,
            encryption,
            inbound_tag,
            generation: AtomicU64::new(0),
            sync_lock: tokio::sync::Mutex::new(()),
        }
    }

    /// Replay the last panel user set without waiting for an etag change, so a
    /// restarted Xray sidecar is rebuilt on the next poll.
    pub async fn reconcile(&self) -> Result<()> {
        let wanted = self.wanted_users.lock().await.clone();
        self.sync_wanted(wanted).await
    }

    pub async fn sync_users(&self, users: &[UserInfo]) -> Result<()> {
        let mut wanted: HashMap<Uuid, i32> = HashMap::with_capacity(users.len());
        for user in users {
            let Ok(uuid) = Uuid::parse_str(&user.uuid) else {
                warn!(user = user.id, "skip xray sync for invalid user uuid");
                continue;
            };
            wanted.insert(uuid, user.id);
        }
        self.sync_wanted(Arc::new(wanted)).await
    }

    async fn sync_wanted(&self, wanted: Arc<HashMap<Uuid, i32>>) -> Result<()> {
        let _sync_guard = self.sync_lock.lock().await;
        *self.wanted_users.lock().await = Arc::clone(&wanted);
        let generation = self
            .generation
            .fetch_add(1, Ordering::Relaxed)
            .saturating_add(1);

        // 1. Reconcile the sidecar user count without holding the records lock.
        let add_only = self.reconcile_sidecar(&wanted).await?;
        if self.generation.load(Ordering::Relaxed) != generation {
            return Ok(());
        }

        // 2. Drop records for users no longer wanted; disable them concurrently.
        let stale: Vec<SyncRecord> = {
            let mut records = self.records.lock().await;
            let stale: Vec<Uuid> = records
                .keys()
                .filter(|uuid| !wanted.contains_key(*uuid))
                .copied()
                .collect();
            stale
                .into_iter()
                .filter_map(|uuid| records.remove(&uuid))
                .collect()
        };
        self.disable_records(stale).await;

        // 3. Compute the ensure list in a short critical section.
        let (pending, replaced): (Vec<(Uuid, i32, SyncRecord)>, Vec<SyncRecord>) = {
            let mut records = self.records.lock().await;
            let mut pending = Vec::new();
            let mut replaced = Vec::new();
            for (&uuid, &user_id) in wanted.iter() {
                match records.get(&uuid) {
                    Some(record)
                        if record.state == SyncState::Active && record.user_id == user_id => {}
                    Some(record) if record.user_id != user_id => {
                        let old = records.remove(&uuid).expect("record checked above");
                        replaced.push(old);
                        pending.push((uuid, user_id, SyncRecord::new(user_id)));
                    }
                    Some(record) => pending.push((uuid, user_id, record.clone())),
                    None => pending.push((uuid, user_id, SyncRecord::new(user_id))),
                }
            }
            (pending, replaced)
        };
        self.disable_records(replaced).await;

        // 4. Ensure users in chunks with bounded concurrency; commit each chunk
        // so a superseded pass cannot clobber newer state wholesale.
        let encryption = self.encryption.clone();
        let bridge_port = self.bridge_port;
        for chunk in pending.chunks(SYNC_CONCURRENCY) {
            if self.generation.load(Ordering::Relaxed) != generation {
                break;
            }
            let chunk: Vec<(Uuid, i32, SyncRecord)> = chunk.to_vec();
            let results = stream::iter(chunk.into_iter().map(|(uuid, user_id, record)| {
                let encryption = encryption.clone();
                let mut record = record;
                async move {
                    let spec = UserSpec {
                        user_id,
                        uuid,
                        bridge_port,
                        encryption: &encryption,
                    };
                    let result = if add_only {
                        self.sync
                            .ensure_user_add_only(&mut record, &spec, generation)
                            .await
                    } else {
                        self.sync.ensure_user(&mut record, &spec, generation).await
                    };
                    (uuid, record, result)
                }
            }))
            .buffer_unordered(SYNC_CONCURRENCY)
            .collect::<Vec<_>>()
            .await;
            let mut records = self.records.lock().await;
            for (uuid, record, result) in results {
                if let Err(error) = &result {
                    // Per-user failures are marked Error and retried next poll;
                    // one bad user must not block the rest of the set.
                    warn!(
                        user = record.user_id,
                        error = %error,
                        "sync xray user failed; retrying next round"
                    );
                }
                records.insert(uuid, record);
            }
        }
        Ok(())
    }

    /// Compare the live inbound user set and repair a diverged sidecar.
    ///
    /// Compares the full email set, not just the count: a sidecar with the same
    /// number of users but a different set (external change, manual cleanup,
    /// partial previous failure) must also trigger a rebuild (m2).
    ///
    /// Returns `true` when the sidecar restarted empty and records were reset,
    /// so the caller can use the add-only fast path (3 RPC per user).
    async fn reconcile_sidecar(&self, wanted: &HashMap<Uuid, i32>) -> Result<bool> {
        let previous: Vec<SyncRecord> = {
            let records = self.records.lock().await;
            records.values().cloned().collect()
        };
        let expected_emails: HashSet<String> = previous
            .iter()
            .filter(|record| record.state == SyncState::Active)
            .map(SyncRecord::email)
            .collect();
        let actual_emails: HashSet<String> = self
            .sync
            .api()
            .inbound_users(&self.inbound_tag)
            .await
            .context("list xray inbound users")?
            .into_iter()
            .collect();
        if actual_emails == expected_emails {
            return Ok(false);
        }
        warn!(
            expected = expected_emails.len(),
            actual = actual_emails.len(),
            "xray inbound user set differs; rebuilding"
        );
        let restart = actual_emails.is_empty() && !expected_emails.is_empty();
        let wanted_emails: HashSet<String> =
            wanted.values().map(|id| format!("user:{id}")).collect();
        for email in &actual_emails {
            if wanted_emails.contains(email) {
                continue;
            }
            if let Err(error) = self.sync.api().remove_inbound_user(email).await {
                warn!(email, error = %error, "remove stale xray user failed");
            }
        }
        self.records.lock().await.clear();
        if restart {
            // The sidecar lost everything: there is nothing to disable, and the
            // ensure pass can skip remove-before-add.
            return Ok(true);
        }
        self.disable_records(previous).await;
        Ok(false)
    }

    /// Disable records with bounded concurrency; failures are logged and the
    /// records are dropped anyway (next sync recreates what is still wanted).
    async fn disable_records(&self, records: Vec<SyncRecord>) {
        if records.is_empty() {
            return;
        }
        let results = stream::iter(records.into_iter().map(|mut record| async move {
            let result = self.sync.disable_user(&mut record).await;
            (record, result)
        }))
        .buffer_unordered(SYNC_CONCURRENCY)
        .collect::<Vec<_>>()
        .await;
        for (record, result) in results {
            if let Err(error) = result {
                warn!(
                    user = record.user_id,
                    error = %error,
                    "disable xray user failed"
                );
            }
        }
    }

    pub async fn disable_all(&self) -> Result<()> {
        let _sync_guard = self.sync_lock.lock().await;
        let records: Vec<SyncRecord> = {
            self.records
                .lock()
                .await
                .drain()
                .map(|(_, record)| record)
                .collect()
        };
        self.disable_records(records).await;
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
        emails: Arc<StdMutex<Vec<String>>>,
        upserts: Arc<AtomicU64>,
        fresh_adds: Arc<AtomicU64>,
        in_flight: Arc<AtomicU64>,
        max_in_flight: Arc<AtomicU64>,
        delay: Duration,
        /// Woken after every simulated RPC so tests can act deterministically
        /// instead of racing with fixed sleeps (m10).
        started: Arc<tokio::sync::Notify>,
    }

    impl FakeApi {
        fn record(&self, call: String) {
            self.calls.lock().unwrap().push(call);
        }

        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }

        fn clear_calls(&self) {
            self.calls.lock().unwrap().clear();
        }

        fn reset_users(&self) {
            self.emails.lock().unwrap().clear();
        }

        fn seed_user(&self, email: &str) {
            self.emails.lock().unwrap().push(email.to_owned());
        }

        fn fresh_adds(&self) -> u64 {
            self.fresh_adds.load(Ordering::SeqCst)
        }

        fn upserts(&self) -> u64 {
            self.upserts.load(Ordering::SeqCst)
        }

        fn max_in_flight(&self) -> u64 {
            self.max_in_flight.load(Ordering::SeqCst)
        }

        fn reset_counters(&self) {
            self.upserts.store(0, Ordering::SeqCst);
            self.fresh_adds.store(0, Ordering::SeqCst);
            self.in_flight.store(0, Ordering::SeqCst);
            self.max_in_flight.store(0, Ordering::SeqCst);
        }

        /// Record a call while tracking in-flight concurrency (optional delay).
        async fn note(&self, call: String) {
            let current = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_in_flight.fetch_max(current, Ordering::SeqCst);
            if !self.delay.is_zero() {
                tokio::time::sleep(self.delay).await;
            }
            self.record(call);
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
            self.started.notify_one();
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
            self.upserts.fetch_add(1, Ordering::SeqCst);
            self.note(format!("add-out:{tag}")).await;
            Ok(())
        }

        async fn add_outbound_fresh(
            &self,
            tag: &str,
            _uuid: Uuid,
            _bridge_port: u16,
            _encryption: &str,
        ) -> anyhow::Result<()> {
            self.fresh_adds.fetch_add(1, Ordering::SeqCst);
            self.note(format!("add-out:{tag}")).await;
            Ok(())
        }

        async fn remove_outbound(&self, tag: &str) -> anyhow::Result<()> {
            self.note(format!("remove-out:{tag}")).await;
            Ok(())
        }

        async fn add_routing(
            &self,
            tag: &str,
            email: &str,
            outbound_tag: &str,
        ) -> anyhow::Result<()> {
            self.upserts.fetch_add(1, Ordering::SeqCst);
            self.note(format!("add-route:{tag}:{email}:{outbound_tag}"))
                .await;
            Ok(())
        }

        async fn add_routing_fresh(
            &self,
            tag: &str,
            email: &str,
            outbound_tag: &str,
        ) -> anyhow::Result<()> {
            self.fresh_adds.fetch_add(1, Ordering::SeqCst);
            self.note(format!("add-route:{tag}:{email}:{outbound_tag}"))
                .await;
            Ok(())
        }

        async fn remove_routing(&self, tag: &str) -> anyhow::Result<()> {
            self.note(format!("remove-route:{tag}")).await;
            Ok(())
        }

        async fn add_inbound_user(&self, email: &str, _uuid: Uuid) -> anyhow::Result<()> {
            self.upserts.fetch_add(1, Ordering::SeqCst);
            self.note(format!("add-user:{email}")).await;
            let mut emails = self.emails.lock().unwrap();
            if !emails.iter().any(|existing| existing == email) {
                emails.push(email.to_owned());
            }
            Ok(())
        }

        async fn add_inbound_user_fresh(&self, email: &str, _uuid: Uuid) -> anyhow::Result<()> {
            self.fresh_adds.fetch_add(1, Ordering::SeqCst);
            self.note(format!("add-user:{email}")).await;
            let mut emails = self.emails.lock().unwrap();
            if !emails.iter().any(|existing| existing == email) {
                emails.push(email.to_owned());
            }
            Ok(())
        }

        async fn remove_inbound_user(&self, email: &str) -> anyhow::Result<()> {
            self.note(format!("remove-user:{email}")).await;
            self.emails
                .lock()
                .unwrap()
                .retain(|existing| existing != email);
            Ok(())
        }

        async fn inbound_users_count(&self, _inbound_tag: &str) -> anyhow::Result<u64> {
            Ok(self.emails.lock().unwrap().len() as u64)
        }

        async fn inbound_users(&self, _inbound_tag: &str) -> anyhow::Result<Vec<String>> {
            Ok(self.emails.lock().unwrap().clone())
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
        let runtime =
            XrayRuntime::new(api.clone(), 22010, "none".to_owned(), "xhttp-in".to_owned());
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
        let runtime =
            XrayRuntime::new(api.clone(), 22010, "none".to_owned(), "xhttp-in".to_owned());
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
        let runtime =
            XrayRuntime::new(api.clone(), 22010, "none".to_owned(), "xhttp-in".to_owned());
        runtime
            .sync_users(&[user(1, Uuid::from_u128(4))])
            .await
            .unwrap();
        runtime.disable_all().await.unwrap();
        assert!(runtime.records.lock().await.is_empty());
        assert!(api.calls().contains(&"remove-user:user:1".to_owned()));
    }

    #[tokio::test]
    async fn rebuilds_after_xray_restart() {
        let api = FakeApi::default();
        let runtime =
            XrayRuntime::new(api.clone(), 22010, "none".to_owned(), "xhttp-in".to_owned());
        let alpha = Uuid::from_u128(5);
        runtime.sync_users(&[user(1, alpha)]).await.unwrap();
        api.reset_users();
        runtime.sync_users(&[user(1, alpha)]).await.unwrap();
        let adds = api
            .calls()
            .iter()
            .filter(|call| *call == "add-user:user:1")
            .count();
        assert_eq!(adds, 2);
        assert!(!api.calls().iter().any(|call| *call == "remove-user:user:1"));
        let records = runtime.records.lock().await;
        assert_eq!(records[&alpha].state, SyncState::Active);
    }

    #[tokio::test]
    async fn rebuild_removes_stale_xray_users() {
        let api = FakeApi::default();
        let runtime =
            XrayRuntime::new(api.clone(), 22010, "none".to_owned(), "xhttp-in".to_owned());
        let alpha = Uuid::from_u128(6);
        runtime.sync_users(&[user(1, alpha)]).await.unwrap();
        api.reset_users();
        api.seed_user("user:8");
        api.seed_user("user:9");
        runtime.sync_users(&[user(1, alpha)]).await.unwrap();
        let calls = api.calls();
        assert!(calls.contains(&"remove-user:user:8".to_owned()));
        assert!(calls.contains(&"remove-user:user:9".to_owned()));
    }

    #[tokio::test]
    async fn reconcile_detects_same_count_different_set() {
        let api = FakeApi::default();
        let runtime =
            XrayRuntime::new(api.clone(), 22010, "none".to_owned(), "xhttp-in".to_owned());
        let alpha = Uuid::from_u128(11);
        runtime.sync_users(&[user(1, alpha)]).await.unwrap();
        // Same count, different email: must still trigger a rebuild.
        api.reset_users();
        api.seed_user("user:99");
        runtime.sync_users(&[user(1, alpha)]).await.unwrap();
        let calls = api.calls();
        assert!(
            calls.contains(&"remove-user:user:99".to_owned()),
            "stale same-count user must be removed: {calls:?}"
        );
        assert!(
            calls.contains(&"remove-user:user:1".to_owned()),
            "diverged rebuild disables previous records"
        );
        let records = runtime.records.lock().await;
        let record = records.get(&alpha).expect("record");
        assert_eq!(record.state, SyncState::Active);
        assert!(record.inbound_user);
    }

    #[tokio::test]
    async fn reconcile_replays_stored_users() {
        let api = FakeApi::default();
        let runtime =
            XrayRuntime::new(api.clone(), 22010, "none".to_owned(), "xhttp-in".to_owned());
        let alpha = Uuid::from_u128(7);
        runtime.sync_users(&[user(1, alpha)]).await.unwrap();
        api.reset_users();
        runtime.reconcile().await.unwrap();
        let adds = api
            .calls()
            .iter()
            .filter(|call| *call == "add-user:user:1")
            .count();
        assert_eq!(adds, 2);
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

    #[tokio::test]
    async fn restart_rebuild_uses_add_only_path() {
        let api = FakeApi::default();
        let runtime =
            XrayRuntime::new(api.clone(), 22010, "none".to_owned(), "xhttp-in".to_owned());
        let users: Vec<UserInfo> = (1..=40)
            .map(|id| user(id, Uuid::from_u128(id as u128)))
            .collect();
        runtime.sync_users(&users).await.unwrap();
        api.reset_users();
        api.reset_counters();
        api.clear_calls();
        runtime.sync_users(&users).await.unwrap();
        assert_eq!(api.upserts(), 0, "restart path must skip remove-before-add");
        assert_eq!(
            api.fresh_adds(),
            40 * 3,
            "add-only rebuild is 3 RPC per user"
        );
        let records = runtime.records.lock().await;
        assert_eq!(records.len(), 40);
        assert!(
            records
                .values()
                .all(|record| record.state == SyncState::Active)
        );
    }

    #[tokio::test]
    async fn sync_users_is_concurrently_bounded() {
        let api = FakeApi {
            delay: Duration::from_millis(5),
            ..FakeApi::default()
        };
        let runtime =
            XrayRuntime::new(api.clone(), 22010, "none".to_owned(), "xhttp-in".to_owned());
        let users: Vec<UserInfo> = (1..=200)
            .map(|id| user(id, Uuid::from_u128(id as u128 + 1000)))
            .collect();
        let started = std::time::Instant::now();
        runtime.sync_users(&users).await.unwrap();
        assert!(
            api.max_in_flight() <= SYNC_CONCURRENCY as u64,
            "concurrency must stay within the configured cap"
        );
        assert!(api.max_in_flight() > 1, "users must sync concurrently");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "bounded concurrency should beat the 3 s serial baseline"
        );
    }

    #[tokio::test]
    async fn generation_guard_discards_superseded_chunks() {
        let api = FakeApi {
            delay: Duration::from_millis(5),
            ..FakeApi::default()
        };
        let runtime = Arc::new(XrayRuntime::new(
            api.clone(),
            22010,
            "none".to_owned(),
            "xhttp-in".to_owned(),
        ));
        let users: Vec<UserInfo> = (1..=200)
            .map(|id| user(id, Uuid::from_u128(id as u128 + 5000)))
            .collect();
        let first = {
            let runtime = runtime.clone();
            let users = users.clone();
            tokio::spawn(async move { runtime.sync_users(&users).await })
        };
        // Deterministic supersede: wait until the first RPC has actually run,
        // then bump the generation. No fixed sleep race (m10).
        tokio::time::timeout(Duration::from_secs(2), api.started.notified())
            .await
            .expect("sync must start");
        runtime.generation.fetch_add(1, Ordering::Relaxed);
        first.await.unwrap().unwrap();
        assert!(
            api.upserts() < 600,
            "a superseded pass must stop before all users: {} RPC",
            api.upserts()
        );
        assert!(
            runtime.records.lock().await.len() < 200,
            "only chunks committed before the supersede may remain"
        );
        let final_user = Uuid::from_u128(99_999);
        runtime.sync_users(&[user(999, final_user)]).await.unwrap();
        let records = runtime.records.lock().await;
        assert_eq!(records.len(), 1, "the final wanted set wins");
        assert!(records.contains_key(&final_user));
        assert_eq!(records[&final_user].state, SyncState::Active);
    }

    #[tokio::test]
    async fn sync_5000_users_is_bounded_and_add_only_on_restart() {
        let api = FakeApi::default();
        let runtime =
            XrayRuntime::new(api.clone(), 22010, "none".to_owned(), "xhttp-in".to_owned());
        let users: Vec<UserInfo> = (1..=5000)
            .map(|id| user(id, Uuid::from_u128(id as u128 + 100_000)))
            .collect();
        let started = std::time::Instant::now();
        runtime.sync_users(&users).await.unwrap();
        assert_eq!(api.upserts(), 5000 * 3);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "5000 users without artificial sleeps should be fast: {:?}",
            started.elapsed()
        );
        assert_eq!(runtime.records.lock().await.len(), 5000);

        // Sidecar restart: the empty-state rebuild is add-only (3 RPC/user).
        api.reset_users();
        api.reset_counters();
        runtime.sync_users(&users).await.unwrap();
        assert_eq!(api.upserts(), 0, "restart must skip remove-before-add");
        assert_eq!(api.fresh_adds(), 5000 * 3);
        let records = runtime.records.lock().await;
        assert_eq!(records.len(), 5000);
        assert!(
            records
                .values()
                .all(|record| record.state == SyncState::Active)
        );
    }
}
