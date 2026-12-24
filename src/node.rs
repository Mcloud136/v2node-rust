use anyhow::{Result, anyhow, bail};
use arc_swap::ArcSwap;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    io::Write,
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{sync::Mutex, task::JoinHandle, time::sleep};
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use tracing::{info, warn};
use uuid::Uuid;

use crate::{
    acme::AcmeManager,
    bridge::{BridgeConfig, BridgeListener},
    config::{AppConfig, NodeConfig, RuntimeConfig},
    encryption::EncryptionServer,
    limits::ConnectionLimiter,
    listener::{ListenerConfig, NodeListener},
    panel::{NodeInfo, PanelClient, TrafficReportError, UserInfo, UserTraffic},
    state::{NodeState, UserEntry},
    tls::TlsManager,
    vless::VlessContext,
    xray_api::XrayGrpcApi,
    xray_runtime::XrayRuntime,
};

enum ActiveListener {
    Ws(NodeListener),
    Bridge(BridgeListener),
}

impl ActiveListener {
    async fn wait(self) {
        match self {
            Self::Ws(listener) => listener.wait().await,
            Self::Bridge(listener) => listener.wait().await,
        }
    }
}

/// Handle to the per-node background loops.
///
/// `poll` can be aborted on its own during shutdown: while sessions drain it
/// must not rebind the listener (which would accept new connections) or
/// re-add Xray users after `disable_all`.
struct BackgroundTasks {
    poll: JoinHandle<()>,
    others: Vec<JoinHandle<()>>,
}

impl BackgroundTasks {
    fn abort_poll(&self) {
        self.poll.abort();
    }

    async fn abort_all(self) {
        self.poll.abort();
        let _ = self.poll.await;
        for task in self.others {
            task.abort();
            let _ = task.await;
        }
    }
}

enum ListenerPlan {
    Ws(Arc<ListenerConfig>),
    Bridge(Arc<BridgeConfig>),
}

struct ListenerSlot {
    listener: ActiveListener,
    token: CancellationToken,
    plan: ListenerPlan,
    context: Arc<VlessContext>,
}

fn listener_plan(
    info: &NodeInfo,
    runtime: &RuntimeConfig,
    tls: &TlsManager,
    connection_limit: Option<Arc<ConnectionLimiter>>,
) -> Result<ListenerPlan> {
    if info.is_xhttp() {
        Ok(ListenerPlan::Bridge(Arc::new(BridgeConfig::from_node(
            info,
            connection_limit,
            Duration::from_secs(runtime.tcp_keepalive_secs),
        )?)))
    } else {
        Ok(ListenerPlan::Ws(Arc::new(ListenerConfig::from_node(
            info,
            runtime,
            tls,
            connection_limit,
        )?)))
    }
}

async fn start_listener(
    plan: &ListenerPlan,
    context: Arc<VlessContext>,
    token: CancellationToken,
    tracker: TaskTracker,
) -> Result<ActiveListener> {
    match plan {
        ListenerPlan::Ws(config) => NodeListener::start(config.clone(), context, token, tracker)
            .await
            .map(ActiveListener::Ws),
        ListenerPlan::Bridge(config) => {
            BridgeListener::start(config.clone(), context, token, tracker)
                .await
                .map(ActiveListener::Bridge)
        }
    }
}

fn inherit_capability_state(plan: ListenerPlan, previous: &ListenerPlan) -> ListenerPlan {
    match (plan, previous) {
        (ListenerPlan::Ws(config), ListenerPlan::Ws(previous)) => {
            let mut rebound = (*config).clone();
            rebound.inherit_capability_state(previous);
            ListenerPlan::Ws(Arc::new(rebound))
        }
        (plan, _) => plan,
    }
}

fn same_connection_limit(
    left: &Option<Arc<ConnectionLimiter>>,
    right: &Option<Arc<ConnectionLimiter>>,
) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => Arc::ptr_eq(left, right),
        (None, None) => true,
        _ => false,
    }
}

pub struct NodeRuntime {
    pub node_id: i32,
    node_config: NodeConfig,
    runtime: Arc<RuntimeConfig>,
    acme: AcmeManager,
    tls: TlsManager,
    node_info: Arc<ArcSwap<NodeInfo>>,
    connection_limit: Option<Arc<ConnectionLimiter>>,
    cancel: CancellationToken,
    state: Arc<NodeState>,
    listener_slot: Arc<Mutex<Option<ListenerSlot>>>,
    traffic: Arc<Mutex<TrafficReporter>>,
    xray: Option<Arc<XrayRuntime<XrayGrpcApi>>>,
    tasks: Option<BackgroundTasks>,
    /// Tracks every accepted session so shutdown can wait for in-flight work.
    /// Listener hot-swaps keep spawning into the same tracker; only `stop`
    /// closes it.
    tracker: TaskTracker,
}

impl NodeRuntime {
    pub async fn start(
        node_config: NodeConfig,
        runtime: Arc<RuntimeConfig>,
        acme: AcmeManager,
        connection_limit: Option<Arc<ConnectionLimiter>>,
        parent_cancel: CancellationToken,
    ) -> Result<Self> {
        let cancel = parent_cancel.child_token();
        let client = PanelClient::new(&node_config, &runtime)?;
        let node_info = client
            .get_node_config()
            .await?
            .ok_or_else(|| anyhow!("initial node config is empty"))?;
        let users = client.get_user_list().await?.unwrap_or_default();
        let alive = client.get_alive_list().await;

        let state = Arc::new(NodeState::new());
        let startup_traffic = apply_users(&state, &users);
        if let Some(alive) = alive {
            state.limiter.update_alive(alive);
        }
        let encryption = build_encryption(&node_info)?;

        let tls = TlsManager::new();
        ensure_acme_certificate(&acme, &node_info, &runtime, &tls).await;
        tls.apply_node(&node_info, &runtime)?;
        let node_info = Arc::new(ArcSwap::from_pointee(node_info));
        let xray = if node_info.load_full().is_xhttp() && !node_info.load_full().bridge_fallback() {
            let runtime = Arc::new(XrayRuntime::connect(&node_info.load_full()).await?);
            runtime.sync_users(&users).await?;
            Some(runtime)
        } else {
            None
        };
        let vless_context = Arc::new(VlessContext {
            state: state.clone(),
            runtime: runtime.clone(),
            node: node_info.load_full(),
            encryption,
            cancel: cancel.clone(),
            dns: Default::default(),
        });
        let plan = listener_plan(
            &node_info.load_full(),
            &runtime,
            &tls,
            connection_limit.clone(),
        )?;
        let tracker = TaskTracker::new();
        let listener_token = cancel.child_token();
        let listener = start_listener(
            &plan,
            vless_context.clone(),
            listener_token.clone(),
            tracker.clone(),
        )
        .await?;
        log_connection_capacity(&node_config.node_id, &runtime);
        crate::multipath::log_quota(&node_config.node_id);
        let listener_slot = Arc::new(Mutex::new(Some(ListenerSlot {
            listener,
            token: listener_token,
            plan,
            context: vless_context,
        })));
        let mut reporter = TrafficReporter::new(
            client.clone(),
            runtime.push_idempotency,
            &runtime.traffic_spool_path,
        );
        reporter.load_spool();
        // Fresh store means the diff is normally empty; keep the settlement
        // path explicit so a future pre-seeded store cannot silently drop it.
        reporter.add_all(&startup_traffic);
        let traffic = Arc::new(Mutex::new(reporter));
        let tasks = spawn_background_tasks(
            client,
            state.clone(),
            tls.clone(),
            acme.clone(),
            node_info.clone(),
            listener_slot.clone(),
            runtime.clone(),
            connection_limit.clone(),
            traffic.clone(),
            xray.clone(),
            cancel.clone(),
            node_config.node_id,
            tracker.clone(),
        );

        info!(
            node_id = node_config.node_id,
            users = state.users.len(),
            "node runtime started"
        );
        Ok(Self {
            node_id: node_config.node_id,
            node_config,
            runtime,
            acme,
            tls,
            node_info,
            connection_limit,
            cancel,
            state,
            listener_slot,
            traffic,
            xray,
            tasks: Some(tasks),
            tracker,
        })
    }

    pub async fn apply_config(
        &mut self,
        node_config: NodeConfig,
        runtime: Arc<RuntimeConfig>,
        acme: AcmeManager,
        connection_limit: Option<Arc<ConnectionLimiter>>,
    ) -> Result<()> {
        if node_config != self.node_config {
            return Err(anyhow!(
                "node {} connection config changed; restart required",
                node_config.node_id
            ));
        }
        let info = self.node_info.load_full();
        ensure_acme_certificate(&acme, &info, &runtime, &self.tls).await;
        self.tls.apply_node(&info, &runtime)?;
        let encryption = match build_encryption(&info) {
            Ok(value) => value,
            Err(error) => {
                if let Err(restore_error) = self.tls.apply_node(&info, &self.runtime) {
                    warn!(node_id = self.node_id, error = %restore_error, "restore previous TLS config failed");
                }
                return Err(error);
            }
        };
        let plan = match listener_plan(&info, &runtime, &self.tls, connection_limit.clone()) {
            Ok(value) => value,
            Err(error) => {
                if let Err(restore_error) = self.tls.apply_node(&info, &self.runtime) {
                    warn!(node_id = self.node_id, error = %restore_error, "restore previous TLS config failed");
                }
                return Err(error);
            }
        };
        let context = Arc::new(VlessContext {
            state: self.state.clone(),
            runtime: runtime.clone(),
            node: info,
            encryption,
            cancel: self.cancel.clone(),
            dns: Default::default(),
        });

        // Stop background tasks first so poll_loop cannot apply a competing
        // update while the listener state is being swapped. Aborting the
        // report loop mid-request leaves Sending batches; requeue them before
        // the drain so they are replayed idempotently instead of being dropped
        // after the 240 s unknown window (M3).
        self.abort_tasks().await;
        self.requeue_inflight_traffic().await;
        self.drain_traffic(Duration::from_secs(self.runtime.drain_timeout_secs.max(1)))
            .await;

        if let Err(error) = self.apply_listener(plan, context).await {
            let current = self.node_info.load_full();
            if let Err(restore_error) = self.tls.apply_node(&current, &self.runtime) {
                warn!(node_id = self.node_id, error = %restore_error, "restore previous TLS config failed");
            }
            let old_runtime = self.runtime.clone();
            let old_acme = self.acme.clone();
            let old_limit = self.connection_limit.clone();
            if let Err(restart_error) = self.restart_tasks(old_runtime, old_acme, old_limit).await {
                warn!(node_id = self.node_id, error = %restart_error, "restore background tasks failed");
            }
            return Err(error);
        }

        self.runtime = runtime;
        self.acme = acme;
        self.connection_limit = connection_limit;
        let new_runtime = self.runtime.clone();
        let new_acme = self.acme.clone();
        let new_limit = self.connection_limit.clone();
        self.restart_tasks(new_runtime, new_acme, new_limit).await?;
        info!(node_id = self.node_id, "node config applied in place");
        Ok(())
    }

    async fn apply_listener(
        &mut self,
        plan: ListenerPlan,
        context: Arc<VlessContext>,
    ) -> Result<()> {
        let mut slot = self.listener_slot.lock().await;
        let Some(existing) = slot.take() else {
            let token = self.cancel.child_token();
            let listener =
                start_listener(&plan, context.clone(), token.clone(), self.tracker.clone()).await?;
            *slot = Some(ListenerSlot {
                listener,
                token,
                plan,
                context,
            });
            return Ok(());
        };
        let same_plan = match (&existing.plan, &plan) {
            (ListenerPlan::Ws(old), ListenerPlan::Ws(new)) => {
                // bind/backlog require a socket rebind. Everything else that
                // affects future accepts (tcp_keepalive, relay buffer, the
                // shared connection limiter) is swapped into the live
                // ListenerConfig via update(), so no rebind is needed (m5).
                old.bind == new.bind && old.backlog == new.backlog
            }
            (ListenerPlan::Bridge(old), ListenerPlan::Bridge(new)) => {
                old.bind == new.bind
                    && same_connection_limit(&old.connection_limit, &new.connection_limit)
            }
            _ => false,
        };
        if same_plan {
            match (&existing.listener, &plan) {
                (ActiveListener::Ws(listener), ListenerPlan::Ws(config)) => {
                    listener.update(config.clone(), context.clone());
                }
                (ActiveListener::Bridge(listener), ListenerPlan::Bridge(config)) => {
                    // Hot-swap the full config so keepalive/limiter changes
                    // apply to future accepts without a rebind (m5).
                    listener.update(config.clone(), context.clone());
                }
                _ => {}
            }
            *slot = Some(ListenerSlot {
                listener: existing.listener,
                token: existing.token,
                plan,
                context,
            });
            return Ok(());
        }
        existing.token.cancel();
        existing.listener.wait().await;
        let plan = inherit_capability_state(plan, &existing.plan);
        let token = self.cancel.child_token();
        match start_listener(&plan, context.clone(), token.clone(), self.tracker.clone()).await {
            Ok(listener) => {
                *slot = Some(ListenerSlot {
                    listener,
                    token,
                    plan,
                    context,
                });
                Ok(())
            }
            Err(error) => {
                let restore_token = self.cancel.child_token();
                match start_listener(
                    &existing.plan,
                    existing.context.clone(),
                    restore_token.clone(),
                    self.tracker.clone(),
                )
                .await
                {
                    Ok(listener) => {
                        *slot = Some(ListenerSlot {
                            listener,
                            token: restore_token,
                            plan: existing.plan,
                            context: existing.context,
                        });
                        warn!(node_id = self.node_id, error = %error, "listener rebind failed; previous listener restored");
                    }
                    Err(restore_error) => {
                        warn!(node_id = self.node_id, error = %restore_error, "listener rebind failed and previous listener could not be restored");
                    }
                }
                Err(error)
            }
        }
    }

    async fn abort_tasks(&mut self) {
        if let Some(tasks) = self.tasks.take() {
            tasks.abort_all().await;
        }
    }

    /// Flush per-user counters the report loop has not taken yet (pre-existing
    /// billing window) into the reporter before the final drain.
    async fn flush_residual_counters(&self) {
        let (users, bytes) = flush_counters_to_reporter(&self.state, &self.traffic).await;
        if users > 0 {
            info!(
                node_id = self.node_id,
                users, bytes, "flushed residual traffic counters on shutdown"
            );
        }
    }

    /// Convert Sending batches left by an aborted report task into replayable
    /// Unknown state and persist the spool (M3).
    async fn requeue_inflight_traffic(&self) {
        let mut reporter = self.traffic.lock().await;
        reporter.requeue_sending();
        reporter.write_spool_if_dirty();
    }

    async fn drain_traffic(&self, timeout: Duration) {
        let deadline = tokio::time::Instant::now() + timeout;
        self.drain_traffic_until(deadline).await;
    }

    /// Drain with an absolute deadline shared with the rest of shutdown.
    async fn drain_traffic_until(&self, deadline: tokio::time::Instant) {
        finish_traffic(&self.traffic, deadline).await;
        let reporter = self.traffic.lock().await;
        if !reporter.is_empty() {
            warn!(
                node_id = self.node_id,
                bytes = reporter.pending_bytes(),
                "traffic pending remains after drain; spooled for next start"
            );
        }
    }

    async fn restart_tasks(
        &mut self,
        runtime: Arc<RuntimeConfig>,
        acme: AcmeManager,
        connection_limit: Option<Arc<ConnectionLimiter>>,
    ) -> Result<()> {
        let client = PanelClient::new(&self.node_config, &runtime)?;
        {
            let mut reporter = self.traffic.lock().await;
            reporter.rebind(
                client.clone(),
                runtime.push_idempotency,
                &runtime.traffic_spool_path,
            );
        }
        self.tasks = Some(spawn_background_tasks(
            client,
            self.state.clone(),
            self.tls.clone(),
            acme,
            self.node_info.clone(),
            self.listener_slot.clone(),
            runtime,
            connection_limit,
            self.traffic.clone(),
            self.xray.clone(),
            self.cancel.clone(),
            self.node_id,
            self.tracker.clone(),
        ));
        Ok(())
    }

    /// Graceful shutdown with a strict wall-clock bound of roughly
    /// `drain_timeout + 2 s` (1 s forced-cancel wait + 1 s spool flush).
    ///
    /// Order (2026-12-04 review M2):
    /// 1. stop accepting;
    /// 2. abort the poll task so it cannot rebind the listener or re-add Xray
    ///    users after `disable_all`;
    /// 3. `disable_all` bounded by the shared drain budget;
    /// 4. tracker drain bounded by the remaining budget;
    /// 5. force-cancel + short wait;
    /// 6. close links, then bounded traffic drain (each request has an
    ///    absolute deadline, Sending is requeued, spool flush is bounded);
    /// 7. abort the remaining background tasks.
    pub async fn stop(self) {
        let drain = Duration::from_secs(self.runtime.drain_timeout_secs.max(1));
        let deadline = tokio::time::Instant::now() + drain;

        // 1. Stop accepting new connections; in-flight sessions keep running.
        if let Some(slot) = self.listener_slot.lock().await.take() {
            slot.token.cancel();
            slot.listener.wait().await;
        }
        // 2. Stop config/user polling now: a poll landing during the drain must
        // not rebind the listener or re-add users to a disabled Xray sidecar.
        if let Some(tasks) = &self.tasks {
            tasks.abort_poll();
        }
        // 3. Disable Xray users within the shared budget (no unbounded RPC).
        if let Some(xray) = &self.xray {
            match tokio::time::timeout_at(deadline, xray.disable_all()).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    warn!(node_id = self.node_id, error = %error, "disable xray users on shutdown failed");
                }
                Err(_) => {
                    warn!(
                        node_id = self.node_id,
                        "disable xray users timed out during shutdown; continuing"
                    );
                }
            }
        }
        // 4. Wait for in-flight sessions up to the remaining budget. The
        // tracker keeps tracking tasks spawned before close(), so listener
        // hot-swaps are safe.
        self.tracker.close();
        let drained = tokio::time::timeout_at(deadline, self.tracker.wait())
            .await
            .is_ok();
        if !drained {
            warn!(
                node_id = self.node_id,
                timeout_secs = drain.as_secs(),
                "graceful drain timed out; forcing in-flight sessions closed"
            );
        }
        // 5. Force-cancel whatever is left (no-op for sessions that finished).
        self.cancel.cancel();
        if !drained {
            let _ = tokio::time::timeout(Duration::from_secs(1), self.tracker.wait()).await;
        }
        // 6. Close the link table, flush counters the report loop has not
        // taken yet, then drain traffic under the same deadline.
        self.state.links.close_all();
        self.flush_residual_counters().await;
        self.requeue_inflight_traffic().await;
        self.drain_traffic_until(deadline).await;
        // 7. Background loops last.
        if let Some(tasks) = self.tasks {
            tasks.abort_all().await;
        }
        info!(node_id = self.node_id, "node runtime stopped");
    }
}

/// Estimate steady-state per-connection buffer usage from the configured
/// relay buffer. WS connections additionally hold WS-internal buffers and a
/// duplex buffer; TLS terminates inside rustls/Xray, not counted here.
fn estimate_connection_kib(runtime: &RuntimeConfig) -> usize {
    let relay_kib = runtime.relay_buffer_size / 1024;
    // Two relay directions + one duplex + two WS-internal buffers (16 KiB).
    relay_kib * 3 + 32
}

fn log_connection_capacity(node_id: &i32, runtime: &RuntimeConfig) {
    let per_conn_kib = estimate_connection_kib(runtime);
    let total_mib = runtime
        .max_connections
        .saturating_mul(per_conn_kib)
        .div_ceil(1024);
    info!(
        node_id,
        max_connections = runtime.max_connections,
        relay_buffer_kib = runtime.relay_buffer_size / 1024,
        per_connection_kib = per_conn_kib,
        worst_case_buffer_mib = total_mib,
        "connection buffer capacity estimate"
    );
}

/// Wait for tracked sessions to finish after `close()`, bounded by `timeout`.
/// Returns `true` when all tracked tasks completed in time. Used by the
/// shutdown-path unit tests; production `stop` uses an absolute deadline.
#[cfg(test)]
async fn drain_tracker(tracker: &TaskTracker, timeout: Duration) -> bool {
    tracker.close();
    tokio::time::timeout(timeout, tracker.wait()).await.is_ok()
}

async fn ensure_acme_certificate(
    acme: &AcmeManager,
    info: &NodeInfo,
    runtime: &RuntimeConfig,
    tls: &TlsManager,
) {
    if !matches!(info.cert_mode(), "dns" | "http") {
        return;
    }
    let Some(settings) = info.tls_settings() else {
        warn!("ACME node has no tls_settings");
        return;
    };
    if let Err(error) = acme.ensure_certificate(settings, runtime, tls).await {
        // A transient ACME failure must not take down a node that still has a
        // usable certificate on disk; tls.apply_node will fail if none exists.
        warn!(error = %error, "ACME certificate check failed");
    }
}

const MAX_BATCH_USERS: usize = 500;
const UNKNOWN_REPLAY_SECS: u64 = 240;
const SPOOL_VERSION: u32 = 1;
const RETRY_BASE_SECS: u64 = 2;
const RETRY_MAX_SECS: u64 = 60;
/// Report-loop delivery pass cap; a black-hole panel must not hold the
/// single-sender lock (and thus shutdown drain) forever.
const MAX_DELIVER_BUDGET: Duration = Duration::from_secs(60);
/// Poll-loop delivery cap: user/Xray sync must not stall behind traffic pushes.
const POLL_DELIVER_BUDGET: Duration = Duration::from_secs(5);
/// Bounded wait for the final spool snapshot during drain/shutdown.
const SPOOL_FLUSH_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SpoolEntry {
    uid: i32,
    upload: i64,
    download: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SpoolState {
    NotSent,
    Unknown,
    Sending,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SpoolBatch {
    batch_id: String,
    entries: Vec<SpoolEntry>,
    state: SpoolState,
    unknown_since_unix: u64,
    /// Transient retry bookkeeping. `serde(skip)` keeps the spool format and
    /// `SPOOL_VERSION` unchanged; old files simply load with zero attempts.
    #[serde(skip)]
    attempts: u32,
    #[serde(skip)]
    next_attempt_unix: u64,
}

/// Borrowed view used for serialization: no `batches.clone()` on every state
/// change (P2-2).
#[derive(Debug, Serialize)]
struct SpoolFileRef<'a> {
    version: u32,
    batches: &'a [SpoolBatch],
}

#[derive(Debug, Deserialize)]
struct SpoolFile {
    version: u32,
    batches: Vec<SpoolBatch>,
}

/// Retry backoff for "definitely not sent" / unknown outcomes: 2 s doubling to
/// 60 s.
fn retry_backoff_secs(attempts: u32) -> u64 {
    let shift = attempts.saturating_sub(1).min(5);
    (RETRY_BASE_SECS << shift).min(RETRY_MAX_SECS)
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs())
        .unwrap_or(0)
}

/// Number of distinct uids across the given spool entries.
fn unique_users<'a>(entries: impl Iterator<Item = &'a SpoolEntry>) -> usize {
    entries.map(|entry| entry.uid).collect::<HashSet<_>>().len()
}

/// Merge two entry lists into one list with unique uids and saturating sums.
fn aggregate_entries(left: &[SpoolEntry], right: &[SpoolEntry]) -> Vec<SpoolEntry> {
    let mut merged: BTreeMap<i32, (i64, i64)> = BTreeMap::new();
    for entry in left.iter().chain(right.iter()) {
        let totals = merged.entry(entry.uid).or_insert((0, 0));
        totals.0 = totals.0.saturating_add(entry.upload);
        totals.1 = totals.1.saturating_add(entry.download);
    }
    merged
        .into_iter()
        .map(|(uid, (upload, download))| SpoolEntry {
            uid,
            upload,
            download,
        })
        .collect()
}

enum SpoolJob {
    Write {
        path: PathBuf,
        generation: u64,
        snapshot: Arc<[SpoolBatch]>,
    },
    Delete {
        path: PathBuf,
        generation: u64,
    },
}

impl SpoolJob {
    fn generation(&self) -> u64 {
        match self {
            Self::Write { generation, .. } | Self::Delete { generation, .. } => *generation,
        }
    }
}

#[cfg(test)]
fn test_spool_writes() -> &'static parking_lot::Mutex<HashMap<PathBuf, usize>> {
    static WRITES: std::sync::OnceLock<parking_lot::Mutex<HashMap<PathBuf, usize>>> =
        std::sync::OnceLock::new();
    WRITES.get_or_init(|| parking_lot::Mutex::new(HashMap::new()))
}

/// Serialize and persist one spool job on the blocking pool. Returns the job
/// generation on success so the reporter can clear `spool_dirty` only after the
/// snapshot is actually on disk.
fn write_spool_job(job: SpoolJob) -> Option<u64> {
    match job {
        SpoolJob::Delete { path, generation } => {
            #[cfg(test)]
            {
                *test_spool_writes().lock().entry(path.clone()).or_insert(0) += 1;
            }
            match fs::remove_file(&path) {
                Ok(()) => Some(generation),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(generation),
                Err(error) => {
                    warn!(error = %error, path = %path.display(), "delete traffic spool failed");
                    None
                }
            }
        }
        SpoolJob::Write {
            path,
            generation,
            snapshot,
        } => {
            #[cfg(test)]
            {
                *test_spool_writes().lock().entry(path.clone()).or_insert(0) += 1;
            }
            let data = SpoolFileRef {
                version: SPOOL_VERSION,
                batches: &snapshot,
            };
            match serde_json::to_vec(&data) {
                Ok(bytes) => write_spool_bytes(&path, &bytes).then_some(generation),
                Err(error) => {
                    warn!(error = %error, "serialize traffic spool failed");
                    None
                }
            }
        }
    }
}

fn write_spool_bytes(path: &PathBuf, bytes: &[u8]) -> bool {
    if let Some(parent) = path.parent()
        && let Err(error) = fs::create_dir_all(parent)
    {
        warn!(error = %error, path = %parent.display(), "create traffic spool directory failed");
        return false;
    }
    let temporary = path.with_extension("tmp");
    let result = (|| -> std::io::Result<()> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // Create the temporary file private from the first byte; the
            // explicit chmod below also fixes a stale wider mode.
            options.mode(0o600);
        }
        let mut file = options.open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&temporary, fs::Permissions::from_mode(0o600))?;
        }
        fs::rename(&temporary, path)?;
        #[cfg(unix)]
        {
            // Persist the rename itself so a crash right after this call
            // cannot lose the file (m7).
            if let Some(parent) = path.parent()
                && let Ok(directory) = fs::File::open(parent)
            {
                let _ = directory.sync_all();
            }
        }
        Ok(())
    })();
    if let Err(error) = result {
        warn!(error = %error, path = %path.display(), "write traffic spool failed");
        let _ = fs::remove_file(&temporary);
        return false;
    }
    true
}

/// Single-flight spool writer.
///
/// Every state change submits a full serialized snapshot (built from a borrowed
/// view under the reporter lock) and returns immediately. A dedicated task
/// writes at most one snapshot at a time on the blocking pool; intermediate
/// snapshots are coalesced because each one is a complete state.
#[derive(Clone)]
struct SpoolWriter {
    inner: Arc<SpoolWriterInner>,
}

struct SpoolWriterInner {
    pending: parking_lot::Mutex<Option<SpoolJob>>,
    scheduled: std::sync::atomic::AtomicBool,
    write_lock: tokio::sync::Mutex<()>,
    /// Highest snapshot generation confirmed on disk.
    acked_generation: std::sync::atomic::AtomicU64,
    /// Highest snapshot generation whose serialization/write failed.
    failed_generation: std::sync::atomic::AtomicU64,
}

impl SpoolWriter {
    fn new() -> Self {
        Self {
            inner: Arc::new(SpoolWriterInner {
                pending: parking_lot::Mutex::new(None),
                scheduled: std::sync::atomic::AtomicBool::new(false),
                write_lock: tokio::sync::Mutex::new(()),
                acked_generation: std::sync::atomic::AtomicU64::new(0),
                failed_generation: std::sync::atomic::AtomicU64::new(0),
            }),
        }
    }

    fn acked_generation(&self) -> u64 {
        self.inner
            .acked_generation
            .load(std::sync::atomic::Ordering::Acquire)
    }

    fn failed_generation(&self) -> u64 {
        self.inner
            .failed_generation
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// Whether a snapshot at least as new as `generation` is on disk.
    fn acked_at_least(&self, generation: u64) -> bool {
        self.acked_generation() >= generation
    }

    fn submit(&self, job: SpoolJob) {
        *self.inner.pending.lock() = Some(job);
        if self
            .inner
            .scheduled
            .swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            return;
        }
        if tokio::runtime::Handle::try_current().is_ok() {
            let inner = Arc::clone(&self.inner);
            tokio::spawn(async move { run_spool_writer(inner).await });
        } else {
            // Plain unit tests construct reporters without a runtime; fall back
            // to a synchronous write so state still reaches the spool.
            if let Some(job) = self.inner.pending.lock().take() {
                record_spool_result(&self.inner, job.generation(), write_spool_job(job));
            }
            self.inner
                .scheduled
                .store(false, std::sync::atomic::Ordering::Release);
        }
    }

    /// Wait until the latest queued snapshot has been written.
    ///
    /// Callers in the delivery/shutdown paths wrap this in a deadline:
    /// `deliver_traffic_until` uses the shared send deadline and
    /// `finish_traffic` uses [`SPOOL_FLUSH_TIMEOUT`].
    async fn flush(&self) {
        loop {
            let guard = self.inner.write_lock.lock().await;
            if self.inner.pending.lock().is_none() {
                return;
            }
            drop(guard);
            tokio::task::yield_now().await;
        }
    }
}

fn record_spool_result(inner: &SpoolWriterInner, generation: u64, result: Option<u64>) {
    match result {
        Some(done) => inner
            .acked_generation
            .fetch_max(done, std::sync::atomic::Ordering::AcqRel),
        None => inner
            .failed_generation
            .fetch_max(generation, std::sync::atomic::Ordering::AcqRel),
    };
}

async fn run_spool_writer(inner: Arc<SpoolWriterInner>) {
    loop {
        let guard = inner.write_lock.lock().await;
        let job = inner.pending.lock().take();
        let Some(job) = job else {
            inner
                .scheduled
                .store(false, std::sync::atomic::Ordering::Release);
            drop(guard);
            // Close the submit-after-check race: a snapshot queued between
            // taking the lock and clearing `scheduled` restarts the loop.
            if inner.pending.lock().is_some()
                && !inner
                    .scheduled
                    .swap(true, std::sync::atomic::Ordering::AcqRel)
            {
                continue;
            }
            return;
        };
        let generation = job.generation();
        let result = tokio::task::spawn_blocking(move || write_spool_job(job)).await;
        record_spool_result(&inner, generation, result.ok().flatten());
        drop(guard);
    }
}

struct TrafficReporter {
    client: PanelClient,
    pending: HashMap<i32, (i64, i64)>,
    batches: Vec<SpoolBatch>,
    idempotency: bool,
    spool_path: Option<PathBuf>,
    writer: SpoolWriter,
    spool_dirty: bool,
    /// Incremented on every state change; the snapshot carrying this
    /// generation must reach disk before `spool_dirty` can be cleared.
    spool_generation: u64,
    /// Latest generation handed to the single-flight writer.
    spool_submitted_generation: u64,
    /// Serializes the send phase (report loop, poll loop, shutdown drain) so a
    /// batch is never sent twice concurrently.
    deliver_lock: Arc<tokio::sync::Mutex<()>>,
}

impl TrafficReporter {
    fn new(client: PanelClient, idempotency: bool, spool_path: &str) -> Self {
        let spool_path = if spool_path.trim().is_empty() {
            None
        } else {
            Some(PathBuf::from(spool_path.trim()))
        };
        Self {
            client,
            pending: HashMap::new(),
            batches: Vec::new(),
            idempotency,
            spool_path,
            writer: SpoolWriter::new(),
            spool_dirty: false,
            spool_generation: 0,
            spool_submitted_generation: 0,
            deliver_lock: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    fn rebind(&mut self, client: PanelClient, idempotency: bool, spool_path: &str) {
        self.client = client;
        self.idempotency = idempotency;
        let new_path = if spool_path.trim().is_empty() {
            None
        } else {
            Some(PathBuf::from(spool_path.trim()))
        };
        if self.spool_path != new_path {
            self.spool_path = new_path;
            self.write_spool();
        }
    }

    fn add(&mut self, uid: i32, upload: i64, download: i64) {
        let entry = self.pending.entry(uid).or_insert((0, 0));
        entry.0 = entry.0.saturating_add(upload);
        entry.1 = entry.1.saturating_add(download);
    }

    fn add_all(&mut self, traffic: &[UserTraffic]) {
        for item in traffic {
            self.add(item.uid, item.upload, item.download);
        }
    }

    fn is_empty(&self) -> bool {
        self.pending.is_empty() && self.batches.is_empty()
    }

    fn pending_bytes(&self) -> i64 {
        let pending = self
            .pending
            .values()
            .map(|(upload, download)| upload.saturating_add(*download))
            .fold(0i64, i64::saturating_add);
        let batches = self
            .batches
            .iter()
            .flat_map(|batch| batch.entries.iter())
            .map(|entry| entry.upload.saturating_add(entry.download))
            .fold(0i64, i64::saturating_add);
        pending.saturating_add(batches)
    }

    fn enqueue_pending(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        let entries: Vec<SpoolEntry> = self
            .pending
            .drain()
            .map(|(uid, (upload, download))| SpoolEntry {
                uid,
                upload,
                download,
            })
            .collect();
        for chunk in entries.chunks(MAX_BATCH_USERS) {
            self.batches.push(SpoolBatch {
                batch_id: Uuid::new_v4().to_string(),
                entries: chunk.to_vec(),
                state: SpoolState::NotSent,
                unknown_since_unix: 0,
                attempts: 0,
                next_attempt_unix: 0,
            });
        }
        self.mark_spool_dirty();
    }

    /// Merge adjacent NotSent batches up to `MAX_BATCH_USERS`.
    ///
    /// NotSent batches were never accepted by the panel, so coalescing them
    /// under the first batch id cannot double bill. Unknown/Sending batches are
    /// never merged: their id may already have been processed and must be
    /// replayed verbatim.
    fn merge_not_sent(&mut self) {
        let mut index = 0;
        while index + 1 < self.batches.len() {
            let mergeable = {
                let left = &self.batches[index];
                let right = &self.batches[index + 1];
                left.state == SpoolState::NotSent
                    && right.state == SpoolState::NotSent
                    && unique_users(left.entries.iter().chain(right.entries.iter()))
                        <= MAX_BATCH_USERS
            };
            if mergeable {
                let right = self.batches.remove(index + 1);
                let left = &mut self.batches[index];
                // The panel request body is keyed by uid, so two entries for
                // the same uid would overwrite each other (B1). Aggregate with
                // saturating adds so the merged batch carries the exact sum.
                left.entries = aggregate_entries(&left.entries, &right.entries);
                left.attempts = left.attempts.max(right.attempts);
                left.next_attempt_unix = left.next_attempt_unix.max(right.next_attempt_unix);
                self.mark_spool_dirty();
            } else {
                index += 1;
            }
        }
    }

    fn should_drop_batch(&self, batch: &SpoolBatch) -> bool {
        match batch.state {
            SpoolState::NotSent => false,
            SpoolState::Unknown | SpoolState::Sending => {
                if !self.idempotency || batch.unknown_since_unix == 0 {
                    return true;
                }
                now_unix().saturating_sub(batch.unknown_since_unix) > UNKNOWN_REPLAY_SECS
            }
        }
    }

    fn load_spool(&mut self) {
        let Some(path) = &self.spool_path else {
            return;
        };
        let Ok(bytes) = fs::read(path) else {
            return;
        };
        let spool: SpoolFile = match serde_json::from_slice(&bytes) {
            Ok(spool) => spool,
            Err(error) => {
                warn!(error = %error, "traffic spool is invalid; dropping it");
                let _ = fs::remove_file(path);
                return;
            }
        };
        if spool.version != SPOOL_VERSION {
            warn!(
                version = spool.version,
                "traffic spool version mismatch; dropping it"
            );
            let _ = fs::remove_file(path);
            return;
        }
        let mut kept = Vec::new();
        for mut batch in spool.batches {
            if batch.state == SpoolState::Sending {
                batch.state = SpoolState::Unknown;
                if batch.unknown_since_unix == 0 {
                    batch.unknown_since_unix = now_unix();
                }
            }
            if self.should_drop_batch(&batch) {
                warn!(
                    batch = %batch.batch_id,
                    users = batch.entries.len(),
                    "dropping stale traffic batch from spool"
                );
            } else {
                kept.push(batch);
            }
        }
        self.batches = kept;
        info!(
            batches = self.batches.len(),
            bytes = self.pending_bytes(),
            "traffic spool loaded"
        );
        self.write_spool();
    }

    /// Mark the spool as needing a write; the write itself is coalesced by the
    /// single-flight writer.
    fn write_spool(&mut self) {
        self.mark_spool_dirty();
        self.write_spool_if_dirty();
    }

    fn mark_spool_dirty(&mut self) {
        self.spool_dirty = true;
        self.spool_generation = self.spool_generation.wrapping_add(1);
    }

    /// Clone the current state and hand it to the writer. JSON serialization
    /// and the disk write happen on the blocking pool, not under the reporter
    /// lock. `spool_dirty` is cleared only after the writer acknowledges this
    /// generation; a failed write leaves it set so a later call retries.
    /// Must be called while holding the reporter lock so `batches` is a
    /// consistent snapshot.
    fn write_spool_if_dirty(&mut self) {
        if !self.spool_dirty {
            return;
        }
        let Some(path) = self.spool_path.clone() else {
            return;
        };
        if self.writer.acked_generation() >= self.spool_generation {
            self.spool_dirty = false;
            return;
        }
        if self.spool_submitted_generation >= self.spool_generation
            && self.writer.failed_generation() < self.spool_submitted_generation
        {
            // The newest snapshot is still in flight; the writer coalesces it
            // with any older queued job.
            return;
        }
        self.spool_submitted_generation = self.spool_generation;
        if self.batches.is_empty() {
            self.writer.submit(SpoolJob::Delete {
                path,
                generation: self.spool_generation,
            });
            return;
        }
        let snapshot: Arc<[SpoolBatch]> = Arc::from(self.batches.clone());
        self.writer.submit(SpoolJob::Write {
            path,
            generation: self.spool_generation,
            snapshot,
        });
    }

    /// Wait until the latest spool snapshot is on disk (shutdown drain).
    async fn flush_spool(&self) {
        self.writer.flush().await;
    }

    /// Whether any batch is eligible for a send right now (used by shutdown
    /// drainage to exit early instead of sleeping through retry backoffs).
    fn has_due_batch(&self, now: u64) -> bool {
        self.batches.iter().any(|batch| {
            matches!(batch.state, SpoolState::NotSent | SpoolState::Unknown)
                && batch.next_attempt_unix <= now
        })
    }

    /// Drop expired batches and pick the next due one, marking it Sending.
    fn take_next_outgoing(&mut self, now: u64) -> Option<OutgoingBatch> {
        let mut index = 0;
        while index < self.batches.len() {
            if self.should_drop_batch(&self.batches[index]) {
                let batch = self.batches.remove(index);
                warn!(
                    batch = %batch.batch_id,
                    users = batch.entries.len(),
                    "dropping stale traffic batch"
                );
                self.mark_spool_dirty();
                continue;
            }
            index += 1;
        }
        let index = self.batches.iter().position(|batch| {
            matches!(batch.state, SpoolState::NotSent | SpoolState::Unknown)
                && batch.next_attempt_unix <= now
        })?;
        let from_unknown = self.batches[index].state == SpoolState::Unknown;
        if self.batches[index].unknown_since_unix == 0 {
            self.batches[index].unknown_since_unix = now;
        }
        self.batches[index].state = SpoolState::Sending;
        self.mark_spool_dirty();
        let batch = &self.batches[index];
        let traffic: Vec<UserTraffic> = batch
            .entries
            .iter()
            .map(|entry| UserTraffic {
                uid: entry.uid,
                upload: entry.upload,
                download: entry.download,
            })
            .collect();
        let total = batch
            .entries
            .iter()
            .map(|entry| entry.upload.saturating_add(entry.download))
            .fold(0i64, i64::saturating_add);
        Some(OutgoingBatch {
            batch_id: batch.batch_id.clone(),
            batch_id_arg: self.idempotency.then(|| batch.batch_id.clone()),
            traffic,
            total,
            client: self.client.clone(),
            from_unknown,
        })
    }

    /// Convert any in-memory Sending batch into a restart-safe retry state.
    ///
    /// Called after the report task was aborted mid-request (config hot
    /// reload) or when shutdown cuts a send at its deadline. The batch id and
    /// `unknown_since_unix` are preserved: with `push_idempotency=true` it is
    /// replayed under the same id; without it the existing "unknown outcome is
    /// dropped to avoid double billing" rule applies (M3).
    fn requeue_sending(&mut self) {
        let now = now_unix();
        let mut changed = false;
        for batch in &mut self.batches {
            if batch.state == SpoolState::Sending {
                batch.state = SpoolState::Unknown;
                if batch.unknown_since_unix == 0 {
                    batch.unknown_since_unix = now;
                }
                batch.attempts = batch.attempts.saturating_add(1);
                batch.next_attempt_unix = now.saturating_add(retry_backoff_secs(batch.attempts));
                changed = true;
            }
        }
        if changed {
            self.mark_spool_dirty();
        }
    }

    /// Put a batch selected for sending but never transmitted back into a
    /// retryable state (deadline hit before the request left).
    fn abandon_send(&mut self, outcome: &OutgoingBatch) {
        let Some(index) = self
            .batches
            .iter()
            .position(|batch| batch.batch_id == outcome.batch_id)
        else {
            return;
        };
        let batch = &mut self.batches[index];
        if outcome.from_unknown {
            batch.state = SpoolState::Unknown;
        } else {
            batch.state = SpoolState::NotSent;
            batch.unknown_since_unix = 0;
        }
        batch.next_attempt_unix = 0;
        self.mark_spool_dirty();
    }

    /// Apply the HTTP outcome by batch id; runs under the reporter lock after
    /// the network call has finished. Returns true when the outcome signals a
    /// panel-wide transient failure (429/connect failure or 5xx/unknown) and
    /// the caller must stop the current pass, so a failure storm cannot
    /// amplify into one request per backlog batch. Permanent rejections and
    /// successes keep draining.
    fn apply_outcome(
        &mut self,
        outcome: &OutgoingBatch,
        result: Result<(), TrafficReportError>,
    ) -> bool {
        let Some(index) = self
            .batches
            .iter()
            .position(|batch| batch.batch_id == outcome.batch_id)
        else {
            return false;
        };
        match result {
            Ok(()) => {
                self.batches.remove(index);
                self.mark_spool_dirty();
                false
            }
            Err(error) if error.permanent => {
                tracing::error!(
                    batch = %outcome.batch_id,
                    bytes = outcome.total,
                    users = outcome.traffic.len(),
                    error = %error,
                    "panel permanently rejected traffic batch; dropping it"
                );
                self.batches.remove(index);
                self.mark_spool_dirty();
                false
            }
            Err(error) if error.definitely_not_sent => {
                let batch = &mut self.batches[index];
                if outcome.from_unknown {
                    // May already have landed earlier; keep the id for replay
                    // and disallow merging.
                    batch.state = SpoolState::Unknown;
                } else {
                    batch.state = SpoolState::NotSent;
                    batch.unknown_since_unix = 0;
                }
                batch.attempts = batch.attempts.saturating_add(1);
                let backoff = retry_backoff_secs(batch.attempts);
                batch.next_attempt_unix = now_unix().saturating_add(backoff);
                self.mark_spool_dirty();
                warn!(
                    batch = %outcome.batch_id,
                    bytes = outcome.total,
                    users = outcome.traffic.len(),
                    error = %error,
                    retry_in_secs = backoff,
                    "panel traffic push was not delivered; keeping it for retry"
                );
                true
            }
            Err(error) => {
                if self.idempotency {
                    let batch = &mut self.batches[index];
                    batch.state = SpoolState::Unknown;
                    batch.attempts = batch.attempts.saturating_add(1);
                    let backoff = retry_backoff_secs(batch.attempts);
                    batch.next_attempt_unix = now_unix().saturating_add(backoff);
                    self.mark_spool_dirty();
                    warn!(
                        batch = %outcome.batch_id,
                        bytes = outcome.total,
                        users = outcome.traffic.len(),
                        error = %error,
                        retry_in_secs = backoff,
                        "panel traffic push outcome is unknown; retrying with the same batch id"
                    );
                    true
                } else {
                    tracing::error!(
                        batch = %outcome.batch_id,
                        bytes = outcome.total,
                        users = outcome.traffic.len(),
                        error = %error,
                        "panel traffic push outcome is unknown; dropping the batch to avoid double billing"
                    );
                    self.batches.remove(index);
                    self.mark_spool_dirty();
                    // The batch is gone, but a 5xx still means the panel is
                    // unhealthy: stop the pass instead of walking the backlog.
                    true
                }
            }
        }
    }
}

struct OutgoingBatch {
    batch_id: String,
    batch_id_arg: Option<String>,
    traffic: Vec<UserTraffic>,
    total: i64,
    client: PanelClient,
    /// A previous attempt may already have reached the panel; never merge this
    /// batch with neighbours on retry.
    from_unknown: bool,
}

/// Default report-loop delivery pass (bounded by [`MAX_DELIVER_BUDGET`]).
async fn deliver_traffic(traffic: &Mutex<TrafficReporter>) {
    deliver_traffic_until(traffic, tokio::time::Instant::now() + MAX_DELIVER_BUDGET).await;
}

/// Send due traffic batches outside the reporter lock (P1-1), bounded by an
/// absolute deadline.
///
/// The reporter lock is held only to enqueue/pick a batch and to apply the
/// outcome. `deliver_lock` keeps the report loop, poll loop and shutdown drain
/// from sending the same batch twice; acquiring it is deadline-bounded too so a
/// slow report send cannot stall shutdown. Healthy panels drain the whole due
/// queue (bounded by the deadline); the first retryable failure ends the pass,
/// so a 429/5xx storm cannot turn one cycle into O(backlog) requests. A request
/// cut by the deadline is applied as an unknown outcome, so a batch is never
/// left `Sending`.
async fn deliver_traffic_until(traffic: &Mutex<TrafficReporter>, deadline: tokio::time::Instant) {
    let deliver_lock = {
        let reporter = traffic.lock().await;
        reporter.deliver_lock.clone()
    };
    let Ok(_single_sender) = tokio::time::timeout_at(deadline, deliver_lock.lock()).await else {
        return;
    };
    // Healthy panels drain every due batch (deadline-bounded), so >4000 users
    // per window no longer accumulate. The first retryable failure ends the
    // pass: backoff alone would let the same batch become due again after 2 s
    // while the pass is still walking a large backlog, amplifying a 429/5xx
    // storm to O(backlog) requests.
    loop {
        if tokio::time::Instant::now() >= deadline {
            break;
        }
        let now = now_unix();
        let (outgoing, writer, spool_generation, spool_required) = {
            let mut reporter = traffic.lock().await;
            reporter.enqueue_pending();
            reporter.merge_not_sent();
            let outgoing = reporter.take_next_outgoing(now);
            // Persist Sending (or deletions) before the request leaves so a
            // crash between send and outcome replays the batch id as Unknown.
            reporter.write_spool_if_dirty();
            (
                outgoing,
                reporter.writer.clone(),
                reporter.spool_generation,
                reporter.spool_path.is_some(),
            )
        };
        let Some(outgoing) = outgoing else {
            break;
        };
        // Durability barrier: when a spool is configured, the Sending snapshot
        // must be acknowledged on disk before the request leaves. `flush` only
        // waits for the writer to finish; checking the ack covers serialization
        // and fsync/rename failures. Otherwise a crash would reload the old
        // snapshot and resend an already-acknowledged batch under a new id
        // (duplicate billing without idempotency). If the deadline hits here
        // the request was never transmitted, so the batch goes back to a
        // retryable state instead of "unknown".
        if tokio::time::timeout_at(deadline, writer.flush())
            .await
            .is_err()
        {
            let mut reporter = traffic.lock().await;
            reporter.abandon_send(&outgoing);
            reporter.write_spool_if_dirty();
            break;
        }
        if spool_required && !writer.acked_at_least(spool_generation) {
            let mut reporter = traffic.lock().await;
            reporter.abandon_send(&outgoing);
            reporter.write_spool_if_dirty();
            break;
        }
        let result = match tokio::time::timeout_at(
            deadline,
            outgoing
                .client
                .report_traffic(&outgoing.traffic, outgoing.batch_id_arg.as_deref()),
        )
        .await
        {
            Ok(result) => result,
            Err(_) => Err(TrafficReportError {
                // The request may have reached the panel; treat it as unknown
                // so idempotent replay keeps the same batch id.
                definitely_not_sent: false,
                permanent: false,
                error: anyhow!("traffic delivery deadline exceeded"),
            }),
        };
        let mut reporter = traffic.lock().await;
        let stop_pass = reporter.apply_outcome(&outgoing, result);
        reporter.write_spool_if_dirty();
        if stop_pass {
            break;
        }
    }
}

/// Shutdown / hot-reload drainage: bounded delivery, Sending requeue and a
/// bounded final spool flush. Never leaves a `Sending` batch behind.
async fn finish_traffic(traffic: &Mutex<TrafficReporter>, deadline: tokio::time::Instant) {
    loop {
        deliver_traffic_until(traffic, deadline).await;
        let (empty, due) = {
            let reporter = traffic.lock().await;
            (reporter.is_empty(), reporter.has_due_batch(now_unix()))
        };
        // Stop when nothing is left or everything waits on a retry backoff:
        // there is no point sleeping through the remaining budget.
        if empty || !due || tokio::time::Instant::now() >= deadline {
            break;
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        sleep(remaining.min(Duration::from_millis(500))).await;
    }
    {
        let mut reporter = traffic.lock().await;
        // A report task aborted mid-request leaves Sending behind; never
        // persist that state (M3).
        reporter.requeue_sending();
        reporter.write_spool_if_dirty();
    }
    let reporter = traffic.lock().await;
    let _ = tokio::time::timeout(SPOOL_FLUSH_TIMEOUT, reporter.flush_spool()).await;
}

fn build_encryption(node: &NodeInfo) -> Result<Option<Arc<EncryptionServer>>> {
    let scheme = node.encryption.as_deref().unwrap_or("").trim();
    if scheme.is_empty() || scheme == "none" {
        return Ok(None);
    }
    let settings = node
        .encryption_settings
        .as_ref()
        .ok_or_else(|| anyhow!("VLESS encryption requires encryption_settings"))?;
    let mode = if settings.mode.trim().is_empty() {
        "native"
    } else {
        settings.mode.trim()
    };
    let ticket = if settings.ticket.trim().is_empty() {
        "0s"
    } else {
        settings.ticket.trim()
    };
    let mut parts = vec![scheme.to_owned(), mode.to_owned(), ticket.to_owned()];
    if !settings.server_padding.trim().is_empty() {
        parts.push(settings.server_padding.trim().to_owned());
    }
    parts.push(settings.private_key.trim().to_owned());
    info!(mode = %mode, "VLESS encryption enabled");
    EncryptionServer::from_decryption(&parts.join("."))
}

/// Move residual per-user traffic counters into the reporter during shutdown.
///
/// Only users still present in the user table are settled: the poll task is
/// aborted before this runs and removed users were already taken by
/// `apply_users`, so this cannot double count. The counters are enrolled and
/// spooled immediately, so they survive even when the drain deadline has
/// already passed. Returns `(users, bytes)` for a UUID-free log line.
async fn flush_counters_to_reporter(
    state: &NodeState,
    traffic: &Mutex<TrafficReporter>,
) -> (usize, u64) {
    let counters = state.counters.take_all();
    let mut settled = Vec::new();
    let mut bytes = 0u64;
    for (uuid, up, down) in counters {
        let Some(user) = state.users.get(&uuid) else {
            // Unknown/removed user: apply_users already settled or the user
            // is gone; do not create a batch for it.
            continue;
        };
        if up + down == 0 {
            continue;
        }
        settled.push(UserTraffic {
            uid: user.uid,
            upload: i64::try_from(up).unwrap_or(i64::MAX),
            download: i64::try_from(down).unwrap_or(i64::MAX),
        });
        bytes = bytes.saturating_add(up).saturating_add(down);
    }
    let users = settled.len();
    if !settled.is_empty() {
        let mut reporter = traffic.lock().await;
        reporter.add_all(&settled);
        // Enroll and spool immediately so the last window survives even when
        // the drain deadline has already passed.
        reporter.enqueue_pending();
        reporter.write_spool_if_dirty();
    }
    (users, bytes)
}

fn apply_users(state: &NodeState, users: &[UserInfo]) -> Vec<UserTraffic> {
    let entries: Vec<(Uuid, UserEntry)> = users
        .iter()
        .filter_map(|user| {
            Uuid::parse_str(&user.uuid).ok().map(|uuid| {
                (
                    uuid,
                    UserEntry {
                        uid: user.id,
                        speed_limit: user.speed_limit,
                        device_limit: user.device_limit,
                    },
                )
            })
        })
        .collect();
    let diff = state.users.apply(entries);
    let mut final_traffic = Vec::new();
    for (uuid, entry) in &diff.removed {
        let (up, down) = state.counters.take(uuid);
        if up + down > 0 {
            final_traffic.push(UserTraffic {
                uid: entry.uid,
                upload: up as i64,
                download: down as i64,
            });
        }
        state.links.close_user(uuid);
        state.counters.remove(uuid);
        state.limiter.remove_user(uuid);
    }
    for (uuid, _) in &diff.modified {
        state.limiter.reset_bucket(uuid);
    }
    final_traffic
}

#[allow(clippy::too_many_arguments)]
async fn poll_loop(
    client: PanelClient,
    state: Arc<NodeState>,
    tls: TlsManager,
    acme: AcmeManager,
    node_info: Arc<ArcSwap<NodeInfo>>,
    listener_slot: Arc<Mutex<Option<ListenerSlot>>>,
    runtime: Arc<RuntimeConfig>,
    connection_limit: Option<Arc<ConnectionLimiter>>,
    traffic: Arc<Mutex<TrafficReporter>>,
    xray: Option<Arc<XrayRuntime<XrayGrpcApi>>>,
    cancel: CancellationToken,
    node_id: i32,
    tracker: TaskTracker,
) {
    loop {
        let interval = node_info
            .load()
            .base()
            .pull_seconds(runtime.default_pull_interval_secs)
            .max(1);
        tokio::select! {
            () = sleep(Duration::from_secs(interval)) => {}
            () = cancel.cancelled() => break,
        }

        match client.get_node_config().await {
            Ok(Some(info)) => {
                if let Err(error) = apply_node_update(
                    &state,
                    &tls,
                    &acme,
                    &node_info,
                    &listener_slot,
                    &runtime,
                    connection_limit.clone(),
                    &cancel,
                    &tracker,
                    info,
                )
                .await
                {
                    warn!(node_id, error = %error, "apply node config failed");
                    // The failed config was already cached by the panel client;
                    // clear it so the next poll retries the same config.
                    client.invalidate_node_cache();
                }
            }
            Ok(None) => {}
            Err(error) => warn!(node_id, error = %error, "poll node config failed"),
        }

        let user_update = match client.get_user_list().await {
            Ok(Some(users)) => {
                let removed_traffic = apply_users(&state, &users);
                if !removed_traffic.is_empty() {
                    {
                        let mut reporter = traffic.lock().await;
                        reporter.add_all(&removed_traffic);
                    }
                    // Network sends happen without holding the reporter lock,
                    // and are bounded so a black-hole panel cannot stall user
                    // polling/Xray sync (M2).
                    deliver_traffic_until(
                        &traffic,
                        tokio::time::Instant::now() + POLL_DELIVER_BUDGET,
                    )
                    .await;
                }
                info!(node_id, users = state.users.len(), "user list updated");
                Some(users)
            }
            Ok(None) => None,
            Err(error) => {
                warn!(node_id, error = %error, "poll user list failed");
                None
            }
        };
        if let Some(xray) = &xray {
            let result = match &user_update {
                Some(users) => xray.sync_users(users).await,
                None => xray.reconcile().await,
            };
            if let Err(error) = result {
                warn!(node_id, error = %error, "xray user sync failed");
            }
        }

        if let Some(alive) = client.get_alive_list().await {
            state.limiter.update_alive(alive);
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn apply_node_update(
    state: &Arc<NodeState>,
    tls: &TlsManager,
    acme: &AcmeManager,
    node_info: &Arc<ArcSwap<NodeInfo>>,
    listener_slot: &Arc<Mutex<Option<ListenerSlot>>>,
    runtime: &Arc<RuntimeConfig>,
    connection_limit: Option<Arc<ConnectionLimiter>>,
    cancel: &CancellationToken,
    tracker: &TaskTracker,
    info: NodeInfo,
) -> Result<()> {
    let old_info = node_info.load_full();
    if transport_change_requires_restart(
        old_info.is_xhttp(),
        old_info.bridge_fallback(),
        info.is_xhttp(),
        info.bridge_fallback(),
    ) {
        bail!("network or bridge.fallback change requires restarting v2node-rust");
    }
    ensure_acme_certificate(acme, &info, runtime, tls).await;
    tls.apply_node(&info, runtime)?;
    let prepared = build_encryption(&info).and_then(|encryption| {
        let context = Arc::new(VlessContext {
            state: state.clone(),
            runtime: runtime.clone(),
            node: Arc::new(info.clone()),
            encryption,
            cancel: cancel.clone(),
            dns: Default::default(),
        });
        let plan = listener_plan(&info, runtime, tls, connection_limit)?;
        Ok((context, plan))
    });
    let result = match prepared {
        Ok((context, plan)) => {
            apply_listener_update(
                node_info,
                listener_slot,
                cancel,
                tracker,
                info,
                context,
                plan,
            )
            .await
        }
        Err(error) => Err(error),
    };
    if result.is_err()
        && let Err(error) = tls.apply_node(&old_info, runtime)
    {
        warn!(error = %error, "restore previous TLS config failed");
    }
    result
}

fn transport_change_requires_restart(
    old_xhttp: bool,
    old_fallback: bool,
    new_xhttp: bool,
    new_fallback: bool,
) -> bool {
    old_xhttp != new_xhttp || (old_xhttp && new_xhttp && old_fallback != new_fallback)
}

async fn apply_listener_update(
    node_info: &Arc<ArcSwap<NodeInfo>>,
    listener_slot: &Arc<Mutex<Option<ListenerSlot>>>,
    cancel: &CancellationToken,
    tracker: &TaskTracker,
    info: NodeInfo,
    context: Arc<VlessContext>,
    plan: ListenerPlan,
) -> Result<()> {
    let mut slot = listener_slot.lock().await;
    if let Some(existing) = slot.take() {
        let same_plan = match (&existing.plan, &plan) {
            (ListenerPlan::Ws(old), ListenerPlan::Ws(new)) => {
                // bind/backlog require a socket rebind. Everything else that
                // affects future accepts (tcp_keepalive, relay buffer, the
                // shared connection limiter) is swapped into the live
                // ListenerConfig via update(), so no rebind is needed (m5).
                old.bind == new.bind && old.backlog == new.backlog
            }
            (ListenerPlan::Bridge(old), ListenerPlan::Bridge(new)) => {
                old.bind == new.bind
                    && same_connection_limit(&old.connection_limit, &new.connection_limit)
            }
            _ => false,
        };
        if same_plan {
            match (&existing.listener, &plan) {
                (ActiveListener::Ws(listener), ListenerPlan::Ws(config)) => {
                    listener.update(config.clone(), context.clone());
                }
                (ActiveListener::Bridge(listener), ListenerPlan::Bridge(config)) => {
                    // Hot-swap the full config so keepalive/limiter changes
                    // apply to future accepts without a rebind (m5).
                    listener.update(config.clone(), context.clone());
                }
                _ => {}
            }
            *slot = Some(ListenerSlot {
                listener: existing.listener,
                token: existing.token,
                plan,
                context,
            });
            drop(slot);
            node_info.store(Arc::new(info));
            info!("node config applied");
            return Ok(());
        }
        existing.token.cancel();
        existing.listener.wait().await;
        let plan = inherit_capability_state(plan, &existing.plan);
        let listener_token = cancel.child_token();
        match start_listener(
            &plan,
            context.clone(),
            listener_token.clone(),
            tracker.clone(),
        )
        .await
        {
            Ok(listener) => {
                *slot = Some(ListenerSlot {
                    listener,
                    token: listener_token,
                    plan,
                    context,
                });
                drop(slot);
                node_info.store(Arc::new(info));
                info!("node config applied");
                Ok(())
            }
            Err(error) => {
                warn!(error = %error, "new listener failed; restoring previous listener");
                let token = cancel.child_token();
                match start_listener(
                    &existing.plan,
                    existing.context.clone(),
                    token.clone(),
                    tracker.clone(),
                )
                .await
                {
                    Ok(listener) => {
                        *slot = Some(ListenerSlot {
                            listener,
                            token,
                            plan: existing.plan,
                            context: existing.context,
                        });
                        warn!("previous listener restored");
                    }
                    Err(restore_error) => {
                        warn!(error = %restore_error, "previous listener restore failed; no listener running");
                    }
                }
                Err(error)
            }
        }
    } else {
        let listener_token = cancel.child_token();
        match start_listener(
            &plan,
            context.clone(),
            listener_token.clone(),
            tracker.clone(),
        )
        .await
        {
            Ok(listener) => {
                *slot = Some(ListenerSlot {
                    listener,
                    token: listener_token,
                    plan,
                    context,
                });
                drop(slot);
                node_info.store(Arc::new(info));
                info!("node config applied");
                Ok(())
            }
            Err(error) => Err(error),
        }
    }
}

async fn report_loop(
    client: PanelClient,
    state: Arc<NodeState>,
    node_info: Arc<ArcSwap<NodeInfo>>,
    runtime: Arc<RuntimeConfig>,
    traffic: Arc<Mutex<TrafficReporter>>,
    cancel: CancellationToken,
) {
    let mut pending_online: HashMap<i32, Vec<String>> = HashMap::new();
    loop {
        let interval = node_info
            .load()
            .base()
            .push_seconds(runtime.default_push_interval_secs)
            .max(1);
        tokio::select! {
            () = sleep(Duration::from_secs(interval)) => {}
            () = cancel.cancelled() => break,
        }

        let base = node_info.load().base();
        let min_traffic = base.node_report_min_traffic.max(0) as u64 * 1000;
        let mut totals: HashMap<i32, i64> = HashMap::new();
        {
            let mut reporter = traffic.lock().await;
            for (uuid, user) in state.users.all() {
                let (up, down) = state.counters.take(&uuid);
                if up + down > min_traffic {
                    totals.insert(user.uid, (up + down) as i64);
                    reporter.add(user.uid, up as i64, down as i64);
                } else {
                    state.counters.restore(uuid, up, down);
                }
            }
        }
        // Sending is deliberately outside the reporter lock (P1-1): a slow or
        // throttling panel must not block user-set updates, Xray sync or stop().
        deliver_traffic(&traffic).await;

        // Recent connections (possibly already closed) and currently open
        // links both count as online for this window. Open links are reported
        // again every interval, so long-lived connections stay visible.
        let recent = state.limiter.take_online();
        let active = state.links.active_online();
        let min_online = base.device_online_min_traffic.max(0) * 1000;
        let mut data = std::mem::take(&mut pending_online);
        for (uuid, ips) in recent.into_iter().chain(active) {
            let Some(user) = state.users.get(&uuid) else {
                continue;
            };
            let total = totals.get(&user.uid).copied().unwrap_or(0);
            if total < min_online {
                continue;
            }
            let entry = data.entry(user.uid).or_default();
            for ip in ips {
                let text = ip.to_string();
                if !entry.contains(&text) {
                    entry.push(text);
                }
            }
        }
        if !data.is_empty()
            && let Err(error) = client.report_alive(&data).await
        {
            warn!(error = %error, "report online users failed; will retry next interval");
            pending_online = data;
        }
    }
}

async fn acme_loop(
    acme: AcmeManager,
    tls: TlsManager,
    node_info: Arc<ArcSwap<NodeInfo>>,
    runtime: Arc<RuntimeConfig>,
    cancel: CancellationToken,
) {
    let mut consecutive_failures: u32 = 0;
    loop {
        let interval = acme.config().renew_check_interval_secs.max(1);
        tokio::select! {
            () = sleep(Duration::from_secs(interval)) => {}
            () = cancel.cancelled() => break,
        }
        let info = node_info.load_full();
        if !matches!(info.cert_mode(), "dns" | "http") {
            continue;
        }
        let Some(settings) = info.tls_settings() else {
            continue;
        };
        match acme.ensure_certificate(settings, &runtime, &tls).await {
            Ok(()) => {
                consecutive_failures = 0;
                info!("ACME renewal check completed");
            }
            Err(error) => {
                consecutive_failures = consecutive_failures.saturating_add(1);
                if consecutive_failures >= 3 {
                    // 连续失败升级为 error，但每 3 轮报一次，避免每小时刷屏。
                    if consecutive_failures.is_multiple_of(3) {
                        tracing::error!(
                            consecutive_failures,
                            error = %error,
                            "ACME renewal keeps failing; certificate may expire"
                        );
                    }
                } else {
                    warn!(
                        consecutive_failures,
                        error = %error,
                        "ACME renewal check failed"
                    );
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_background_tasks(
    client: PanelClient,
    state: Arc<NodeState>,
    tls: TlsManager,
    acme: AcmeManager,
    node_info: Arc<ArcSwap<NodeInfo>>,
    listener_slot: Arc<Mutex<Option<ListenerSlot>>>,
    runtime: Arc<RuntimeConfig>,
    connection_limit: Option<Arc<ConnectionLimiter>>,
    traffic: Arc<Mutex<TrafficReporter>>,
    xray: Option<Arc<XrayRuntime<XrayGrpcApi>>>,
    cancel: CancellationToken,
    node_id: i32,
    tracker: TaskTracker,
) -> BackgroundTasks {
    let poll = tokio::spawn(poll_loop(
        client.clone(),
        state.clone(),
        tls.clone(),
        acme.clone(),
        node_info.clone(),
        listener_slot,
        runtime.clone(),
        connection_limit,
        traffic.clone(),
        xray,
        cancel.clone(),
        node_id,
        tracker,
    ));
    let report = tokio::spawn(report_loop(
        client,
        state,
        node_info.clone(),
        runtime.clone(),
        traffic,
        cancel.clone(),
    ));
    let cert = tokio::spawn(cert_loop(
        tls.clone(),
        node_info.clone(),
        runtime.clone(),
        cancel.clone(),
    ));
    let acme_task = tokio::spawn(acme_loop(acme, tls, node_info, runtime, cancel));
    BackgroundTasks {
        poll,
        others: vec![report, cert, acme_task],
    }
}

async fn cert_loop(
    tls: TlsManager,
    node_info: Arc<ArcSwap<NodeInfo>>,
    runtime: Arc<RuntimeConfig>,
    cancel: CancellationToken,
) {
    // 同一天只报一次到期告警，避免日志被每轮检查淹没。
    let mut last_alert_day: i64 = -1;
    loop {
        let interval = runtime.cert_reload_interval_secs.max(1);
        tokio::select! {
            () = sleep(Duration::from_secs(interval)) => {}
            () = cancel.cancelled() => break,
        }
        // Certificate reads and X.509 parsing are blocking work; keep them off
        // the async workers. Cancelling the loop abandons the wait, while the
        // short blocking job finishes in the background.
        let tls_reload = tls.clone();
        let reload = tokio::select! {
            result = tokio::task::spawn_blocking(move || tls_reload.reload_if_changed()) => result,
            () = cancel.cancelled() => break,
        };
        match reload {
            Ok(Ok(true)) => info!("TLS certificate reloaded"),
            Ok(Ok(false)) => {}
            Ok(Err(error)) => warn!(error = %error, "TLS certificate reload failed"),
            Err(error) => warn!(error = %error, "TLS certificate reload task failed"),
        }

        let info = node_info.load_full();
        if !matches!(info.cert_mode(), "file" | "self" | "dns" | "http") {
            continue;
        }
        let Some(settings) = info.tls_settings() else {
            continue;
        };
        if settings.cert_file.trim().is_empty() {
            continue;
        }
        let cert_file = settings.cert_file.clone();
        let days_left = tokio::select! {
            result = tokio::task::spawn_blocking(move || {
                crate::acme::certificate_days_left(&cert_file)
            }) => result,
            () = cancel.cancelled() => break,
        };
        match days_left {
            Ok(Ok(days)) if days <= 14 => {
                let today = unix_day();
                if last_alert_day != today {
                    last_alert_day = today;
                    if days < 0 {
                        tracing::error!(
                            cert_file = %settings.cert_file,
                            "TLS certificate has expired; clients will reject it"
                        );
                    } else if days <= 7 {
                        tracing::error!(
                            days_left = days,
                            cert_file = %settings.cert_file,
                            "TLS certificate expires within 7 days"
                        );
                    } else {
                        warn!(
                            days_left = days,
                            cert_file = %settings.cert_file,
                            "TLS certificate expires within 14 days"
                        );
                    }
                }
            }
            Ok(Ok(_)) => {}
            Ok(Err(error)) => {
                // 尚未签发或 cert_mode 无本地文件时会出现，降为 debug 避免噪声。
                tracing::debug!(error = %error, "check certificate expiry failed");
            }
            Err(error) => {
                tracing::debug!(error = %error, "check certificate expiry task failed");
            }
        }
    }
}

fn unix_day() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| (elapsed.as_secs() / 86_400) as i64)
        .unwrap_or(-1)
}

pub struct NodeManager {
    runtimes: Vec<NodeRuntime>,
    runtime: Arc<RuntimeConfig>,
    connection_limit: Option<Arc<ConnectionLimiter>>,
}

impl NodeManager {
    pub async fn start(config: &AppConfig) -> Result<Self> {
        let parent = CancellationToken::new();
        let runtime = Arc::new(config.runtime.clone());
        // One limiter and one ACME manager per process: MaxConnections is a
        // global cap, and ACME account creation/HTTP-01 binding must be serialized
        // across all nodes.
        let connection_limit = (runtime.max_connections > 0)
            .then(|| Arc::new(ConnectionLimiter::new(runtime.max_connections)));
        let acme = AcmeManager::new(config.acme.clone())?;
        let mut runtimes = Vec::new();
        for node in &config.nodes {
            match NodeRuntime::start(
                node.clone(),
                runtime.clone(),
                acme.clone(),
                connection_limit.clone(),
                parent.clone(),
            )
            .await
            {
                Ok(node_runtime) => runtimes.push(node_runtime),
                Err(error) => {
                    for runtime in runtimes {
                        runtime.stop().await;
                    }
                    return Err(error);
                }
            }
        }
        Ok(Self {
            runtimes,
            runtime,
            connection_limit,
        })
    }

    /// Apply a changed configuration without rebuilding the whole manager.
    ///
    /// Node set changes and per-node panel connection changes still require a
    /// full rebuild; runtime/ACME changes are applied per node, keeping the
    /// listener and existing connections alive when the bind address is stable.
    pub async fn apply_config(&mut self, config: &AppConfig) -> Result<()> {
        if config.nodes.len() != self.runtimes.len() {
            return Err(anyhow!("node set changed; full restart required"));
        }
        for (index, node) in config.nodes.iter().enumerate() {
            if self.runtimes[index].node_id != node.node_id
                || self.runtimes[index].node_config != *node
            {
                return Err(anyhow!(
                    "node {} connection config changed; restart required",
                    node.node_id
                ));
            }
        }
        let runtime = Arc::new(config.runtime.clone());
        let acme = AcmeManager::new(config.acme.clone())?;
        // Adjust the shared limiter in place instead of building a new one:
        // a fresh object would reset the active count and force a listener
        // rebind for Bridge nodes (M1/m5). Shrinking is strict for new
        // admissions and converges as sessions above the cap drain.
        let connection_limit = match (&self.connection_limit, runtime.max_connections) {
            (Some(existing), new_max) if new_max > 0 => {
                existing.set_max(new_max);
                Some(existing.clone())
            }
            (None, new_max) if new_max > 0 => Some(Arc::new(ConnectionLimiter::new(new_max))),
            _ => None,
        };
        for (index, node) in config.nodes.iter().enumerate() {
            self.runtimes[index]
                .apply_config(
                    node.clone(),
                    runtime.clone(),
                    acme.clone(),
                    connection_limit.clone(),
                )
                .await?;
        }
        self.runtime = runtime;
        self.connection_limit = connection_limit;
        Ok(())
    }

    pub async fn stop(self) {
        // Stop all nodes concurrently so N nodes do not multiply the shutdown
        // bound by N (M2).
        futures::future::join_all(self.runtimes.into_iter().map(|runtime| runtime.stop())).await;
    }

    pub fn len(&self) -> usize {
        self.runtimes.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removed_user_traffic_is_returned() {
        let state = NodeState::new();
        let uuid = Uuid::new_v4();
        let user = UserInfo {
            id: 7,
            uuid: uuid.to_string(),
            speed_limit: 0,
            device_limit: 0,
        };
        assert!(apply_users(&state, &[user]).is_empty());
        state.counters.restore(uuid, 10, 20);
        let traffic = apply_users(&state, &[]);
        assert_eq!(traffic.len(), 1);
        assert_eq!(traffic[0].uid, 7);
        assert_eq!(traffic[0].upload, 10);
        assert_eq!(traffic[0].download, 20);
        assert_eq!(state.counters.take(&uuid), (0, 0));
    }

    #[test]
    fn transport_mode_change_requires_restart() {
        assert!(!transport_change_requires_restart(
            false, false, false, false
        ));
        assert!(!transport_change_requires_restart(true, false, true, false));
        assert!(!transport_change_requires_restart(true, true, true, true));
        assert!(transport_change_requires_restart(false, false, true, false));
        assert!(transport_change_requires_restart(true, false, false, false));
        assert!(transport_change_requires_restart(true, false, true, true));
        assert!(transport_change_requires_restart(true, true, true, false));
    }

    fn test_client() -> PanelClient {
        PanelClient::new(
            &NodeConfig {
                api_host: "http://127.0.0.1:1".to_owned(),
                node_id: 1,
                api_key: "test".to_owned(),
                timeout: 1,
                retry_count: Some(0),
            },
            &RuntimeConfig::default(),
        )
        .unwrap()
    }

    #[test]
    fn chunking_splits_by_user_limit() {
        let mut reporter = TrafficReporter::new(test_client(), true, "");
        for uid in 0..(MAX_BATCH_USERS as i32 * 2 + 1) {
            reporter.add(uid, 1, 1);
        }
        reporter.enqueue_pending();
        assert_eq!(reporter.batches.len(), 3);
        assert!(
            reporter
                .batches
                .iter()
                .all(|batch| batch.entries.len() <= MAX_BATCH_USERS)
        );
        assert_eq!(
            reporter.pending_bytes(),
            (MAX_BATCH_USERS as i64 * 2 + 1) * 2
        );
    }

    #[test]
    fn spool_keeps_not_sent_and_drops_stale_unknown() {
        let path = std::env::temp_dir().join(format!("v2node-spool-{}.json", Uuid::new_v4()));
        let batches = vec![
            SpoolBatch {
                batch_id: "keep".to_owned(),
                entries: vec![SpoolEntry {
                    uid: 1,
                    upload: 1,
                    download: 1,
                }],
                state: SpoolState::NotSent,
                unknown_since_unix: 0,
                attempts: 0,
                next_attempt_unix: 0,
            },
            SpoolBatch {
                batch_id: "drop".to_owned(),
                entries: vec![SpoolEntry {
                    uid: 2,
                    upload: 1,
                    download: 1,
                }],
                state: SpoolState::Unknown,
                unknown_since_unix: 1,
                attempts: 0,
                next_attempt_unix: 0,
            },
        ];
        let spool = SpoolFileRef {
            version: SPOOL_VERSION,
            batches: &batches,
        };
        fs::write(&path, serde_json::to_vec(&spool).unwrap()).unwrap();
        let mut reporter = TrafficReporter::new(test_client(), true, path.to_str().unwrap());
        reporter.load_spool();
        assert_eq!(reporter.batches.len(), 1);
        assert_eq!(reporter.batches[0].batch_id, "keep");
        assert!(path.exists());
        let _ = fs::remove_file(path);
    }

    fn test_batch(id: &str, uid: i32, state: SpoolState) -> SpoolBatch {
        SpoolBatch {
            batch_id: id.to_owned(),
            entries: vec![SpoolEntry {
                uid,
                upload: 10,
                download: 20,
            }],
            state,
            unknown_since_unix: 0,
            attempts: 0,
            next_attempt_unix: 0,
        }
    }

    /// Best-effort temporary path cleanup so a failed assertion cannot leave
    /// spool files or blocker directories behind on the shared host.
    struct TestPathGuard(Vec<PathBuf>);

    impl Drop for TestPathGuard {
        fn drop(&mut self) {
            for path in &self.0 {
                if path.is_dir() {
                    let _ = fs::remove_dir_all(path);
                } else {
                    let _ = fs::remove_file(path);
                }
            }
        }
    }

    fn snapshot_job(path: &std::path::Path, generation: u64, batches: &[SpoolBatch]) -> SpoolJob {
        SpoolJob::Write {
            path: path.to_path_buf(),
            generation,
            snapshot: Arc::from(batches.to_vec()),
        }
    }

    fn report_error(definitely_not_sent: bool, permanent: bool) -> TrafficReportError {
        TrafficReportError {
            definitely_not_sent,
            permanent,
            error: anyhow!("test error"),
        }
    }

    #[test]
    fn retry_backoff_grows_and_caps() {
        assert_eq!(retry_backoff_secs(1), 2);
        assert_eq!(retry_backoff_secs(2), 4);
        assert_eq!(retry_backoff_secs(3), 8);
        assert_eq!(retry_backoff_secs(4), 16);
        assert_eq!(retry_backoff_secs(5), 32);
        assert_eq!(retry_backoff_secs(6), 60);
        assert_eq!(retry_backoff_secs(60), 60);
    }

    #[test]
    fn merge_collapses_adjacent_not_sent_only() {
        let mut reporter = TrafficReporter::new(test_client(), true, "");
        reporter.batches = vec![
            test_batch("a", 1, SpoolState::NotSent),
            test_batch("b", 2, SpoolState::NotSent),
            test_batch("u", 3, SpoolState::Unknown),
            test_batch("c", 4, SpoolState::NotSent),
        ];
        reporter.merge_not_sent();
        let ids: Vec<&str> = reporter
            .batches
            .iter()
            .map(|batch| batch.batch_id.as_str())
            .collect();
        assert_eq!(ids, vec!["a", "u", "c"]);
        assert_eq!(reporter.batches[0].entries.len(), 2);
        assert_eq!(reporter.batches[1].entries.len(), 1);
    }

    #[test]
    fn merge_respects_user_limit() {
        let mut reporter = TrafficReporter::new(test_client(), true, "");
        let mut left = test_batch("a", 0, SpoolState::NotSent);
        left.entries = (0..MAX_BATCH_USERS as i32)
            .map(|uid| SpoolEntry {
                uid,
                upload: 1,
                download: 1,
            })
            .collect();
        reporter.batches = vec![left, test_batch("b", 9999, SpoolState::NotSent)];
        reporter.merge_not_sent();
        assert_eq!(reporter.batches.len(), 2);
    }

    #[test]
    fn merge_aggregates_duplicate_uids_instead_of_dropping_bytes() {
        // Two adjacent NotSent batches can legitimately share a uid (429
        // backoff plus a fresh poll, or spool reload plus a new round). The
        // panel body is keyed by uid, so merging must sum, not extend (B1).
        let mut left = test_batch("left", 7, SpoolState::NotSent);
        left.entries[0].upload = 10;
        left.entries[0].download = 20;
        let mut right = test_batch("right", 7, SpoolState::NotSent);
        right.entries[0].upload = 5;
        right.entries[0].download = 7;
        right.entries.push(SpoolEntry {
            uid: 8,
            upload: 1,
            download: 2,
        });
        let mut reporter = TrafficReporter::new(test_client(), true, "");
        reporter.batches = vec![left, right];
        reporter.merge_not_sent();
        assert_eq!(reporter.batches.len(), 1);
        assert_eq!(reporter.batches[0].entries.len(), 2, "uids must be unique");
        let seven = reporter.batches[0]
            .entries
            .iter()
            .find(|entry| entry.uid == 7)
            .unwrap();
        assert_eq!((seven.upload, seven.download), (15, 27));
        let outgoing = reporter.take_next_outgoing(now_unix()).expect("batch");
        assert_eq!(outgoing.traffic.len(), 2);
        assert_eq!(outgoing.total, 15 + 27 + 1 + 2);
        let seven = outgoing.traffic.iter().find(|item| item.uid == 7).unwrap();
        assert_eq!((seven.upload, seven.download), (15, 27));
    }

    #[test]
    fn merge_saturates_duplicate_uid_totals() {
        let mut left = test_batch("left", 7, SpoolState::NotSent);
        left.entries[0].upload = i64::MAX - 5;
        left.entries[0].download = i64::MAX;
        let mut right = test_batch("right", 7, SpoolState::NotSent);
        right.entries[0].upload = 10;
        right.entries[0].download = 10;
        let mut reporter = TrafficReporter::new(test_client(), true, "");
        reporter.batches = vec![left, right];
        reporter.merge_not_sent();
        let entry = &reporter.batches[0].entries[0];
        assert_eq!(entry.upload, i64::MAX, "upload must saturate");
        assert_eq!(entry.download, i64::MAX, "download must saturate");
    }

    #[test]
    fn merge_limits_by_unique_users_not_raw_entries() {
        // 500 distinct users in the left batch plus a right batch that only
        // repeats existing uids: the union still fits, so merging is allowed.
        let mut reporter = TrafficReporter::new(test_client(), true, "");
        let mut left = test_batch("a", 0, SpoolState::NotSent);
        left.entries = (0..MAX_BATCH_USERS as i32)
            .map(|uid| SpoolEntry {
                uid,
                upload: 1,
                download: 1,
            })
            .collect();
        let mut right = test_batch("b", 0, SpoolState::NotSent);
        right.entries = (0..10)
            .map(|uid| SpoolEntry {
                uid,
                upload: 2,
                download: 2,
            })
            .collect();
        reporter.batches = vec![left, right];
        reporter.merge_not_sent();
        assert_eq!(reporter.batches.len(), 1);
        assert_eq!(reporter.batches[0].entries.len(), MAX_BATCH_USERS);
        let first = &reporter.batches[0].entries[0];
        assert_eq!((first.upload, first.download), (3, 3));
    }

    #[test]
    fn take_next_waits_for_backoff_and_marks_sending() {
        let mut reporter = TrafficReporter::new(test_client(), true, "");
        let mut deferred = test_batch("later", 1, SpoolState::NotSent);
        deferred.next_attempt_unix = 100;
        reporter.batches = vec![deferred];
        assert!(reporter.take_next_outgoing(99).is_none());
        reporter
            .batches
            .push(test_batch("now", 2, SpoolState::NotSent));
        let outgoing = reporter.take_next_outgoing(99).expect("due batch");
        assert_eq!(outgoing.batch_id, "now");
        assert!(outgoing.batch_id_arg.is_some());
        assert_eq!(outgoing.total, 30);
        let stored = reporter
            .batches
            .iter()
            .find(|batch| batch.batch_id == "now")
            .unwrap();
        assert_eq!(stored.state, SpoolState::Sending);
        // The deferred batch still waits for its backoff.
        assert!(
            reporter
                .batches
                .iter()
                .find(|batch| batch.batch_id == "later")
                .is_some_and(|batch| batch.state == SpoolState::NotSent)
        );
    }

    #[test]
    fn outcome_429_returns_to_not_sent_with_backoff() {
        let mut reporter = TrafficReporter::new(test_client(), true, "");
        reporter.batches = vec![test_batch("a", 1, SpoolState::NotSent)];
        let outgoing = reporter.take_next_outgoing(now_unix()).expect("batch");
        reporter.apply_outcome(&outgoing, Err(report_error(true, false)));
        let stored = &reporter.batches[0];
        assert_eq!(stored.state, SpoolState::NotSent);
        assert_eq!(stored.attempts, 1);
        assert!(stored.next_attempt_unix > now_unix());
        // The backoff must keep the next pass from retrying immediately.
        assert!(reporter.take_next_outgoing(now_unix()).is_none());
    }

    #[test]
    fn unknown_batches_never_downgrade_after_429() {
        let mut reporter = TrafficReporter::new(test_client(), true, "");
        let mut unknown = test_batch("u", 1, SpoolState::Unknown);
        unknown.unknown_since_unix = now_unix();
        reporter.batches = vec![unknown];
        let outgoing = reporter.take_next_outgoing(now_unix()).expect("batch");
        assert!(outgoing.from_unknown);
        reporter.apply_outcome(&outgoing, Err(report_error(true, false)));
        assert_eq!(reporter.batches[0].state, SpoolState::Unknown);
    }

    #[test]
    fn unknown_outcome_is_replayed_only_with_idempotency() {
        let mut reporter = TrafficReporter::new(test_client(), true, "");
        reporter.batches = vec![test_batch("a", 1, SpoolState::NotSent)];
        let outgoing = reporter.take_next_outgoing(now_unix()).expect("batch");
        reporter.apply_outcome(&outgoing, Err(report_error(false, false)));
        assert_eq!(reporter.batches[0].state, SpoolState::Unknown);
        assert_eq!(reporter.batches[0].batch_id, "a");
        // No merging for Unknown, so the batch id survives for replay.
        reporter.merge_not_sent();
        assert_eq!(reporter.batches.len(), 1);

        let mut reporter = TrafficReporter::new(test_client(), false, "");
        reporter.batches = vec![test_batch("b", 1, SpoolState::NotSent)];
        let outgoing = reporter.take_next_outgoing(now_unix()).expect("batch");
        reporter.apply_outcome(&outgoing, Err(report_error(false, false)));
        assert!(reporter.batches.is_empty());
    }

    #[test]
    fn permanent_failure_drops_batch() {
        let mut reporter = TrafficReporter::new(test_client(), true, "");
        reporter.batches = vec![test_batch("a", 1, SpoolState::NotSent)];
        let outgoing = reporter.take_next_outgoing(now_unix()).expect("batch");
        reporter.apply_outcome(&outgoing, Err(report_error(false, true)));
        assert!(reporter.batches.is_empty());
    }

    #[test]
    fn apply_outcome_reports_whether_to_stop_the_pass() {
        // Success: the batch is cleared and the pass keeps draining.
        let mut reporter = TrafficReporter::new(test_client(), true, "");
        reporter.batches = vec![test_batch("ok", 1, SpoolState::NotSent)];
        let outgoing = reporter.take_next_outgoing(now_unix()).expect("batch");
        assert!(!reporter.apply_outcome(&outgoing, Ok(())));
        assert!(reporter.batches.is_empty());

        // Permanent 4xx: the batch is dropped, but the panel is responsive.
        let mut reporter = TrafficReporter::new(test_client(), true, "");
        reporter.batches = vec![test_batch("bad", 1, SpoolState::NotSent)];
        let outgoing = reporter.take_next_outgoing(now_unix()).expect("batch");
        assert!(!reporter.apply_outcome(&outgoing, Err(report_error(false, true))));
        assert!(reporter.batches.is_empty());

        // 429 / connection failure: retained with backoff and the pass stops.
        let mut reporter = TrafficReporter::new(test_client(), true, "");
        reporter.batches = vec![test_batch("retry", 1, SpoolState::NotSent)];
        let outgoing = reporter.take_next_outgoing(now_unix()).expect("batch");
        assert!(reporter.apply_outcome(&outgoing, Err(report_error(true, false))));
        assert_eq!(reporter.batches[0].state, SpoolState::NotSent);
        assert!(reporter.batches[0].next_attempt_unix > now_unix());

        // 5xx/unknown with idempotency: retained as Unknown and the pass stops.
        let mut reporter = TrafficReporter::new(test_client(), true, "");
        reporter.batches = vec![test_batch("unknown-idem", 1, SpoolState::NotSent)];
        let outgoing = reporter.take_next_outgoing(now_unix()).expect("batch");
        assert!(reporter.apply_outcome(&outgoing, Err(report_error(false, false))));
        assert_eq!(reporter.batches[0].state, SpoolState::Unknown);

        // 5xx/unknown without idempotency: dropped to avoid double billing,
        // but the pass still stops because the panel is unhealthy.
        let mut reporter = TrafficReporter::new(test_client(), false, "");
        reporter.batches = vec![test_batch("unknown-drop", 1, SpoolState::NotSent)];
        let outgoing = reporter.take_next_outgoing(now_unix()).expect("batch");
        assert!(reporter.apply_outcome(&outgoing, Err(report_error(false, false))));
        assert!(reporter.batches.is_empty());
    }

    #[test]
    fn spool_format_stays_version_compatible() {
        let batches = vec![test_batch("a", 1, SpoolState::Unknown)];
        let bytes = serde_json::to_vec(&SpoolFileRef {
            version: SPOOL_VERSION,
            batches: &batches,
        })
        .unwrap();
        let text = String::from_utf8(bytes.clone()).unwrap();
        assert!(!text.contains("attempts"));
        assert!(!text.contains("next_attempt_unix"));
        let parsed: SpoolFile = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(parsed.version, SPOOL_VERSION);
        // Files written before the retry bookkeeping still load.
        let old = r#"{"version":1,"batches":[{"batch_id":"x","entries":[{"uid":1,"upload":1,"download":2}],"state":"not_sent","unknown_since_unix":0}]}"#;
        let parsed: SpoolFile = serde_json::from_str(old).unwrap();
        assert_eq!(parsed.batches[0].attempts, 0);
        assert_eq!(parsed.batches[0].next_attempt_unix, 0);
    }

    #[tokio::test]
    async fn spool_writer_is_single_flight_and_flushes_latest() {
        let path = std::env::temp_dir().join(format!("v2node-spool-sf-{}.json", Uuid::new_v4()));
        let writer = SpoolWriter::new();
        let baseline = test_spool_writes().lock().get(&path).copied().unwrap_or(0);
        let batches = vec![test_batch("a", 1, SpoolState::NotSent)];
        for generation in 1..=50 {
            writer.submit(snapshot_job(&path, generation, &batches));
        }
        writer.flush().await;
        let writes = test_spool_writes().lock().get(&path).copied().unwrap_or(0) - baseline;
        assert!(writes >= 1, "expected at least one write");
        assert!(writes < 50, "writes must be coalesced, got {writes}");
        let stored: SpoolFile = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(stored.batches.len(), 1);
        assert_eq!(stored.batches[0].batch_id, "a");
        let _ = fs::remove_file(path);
    }

    #[tokio::test]
    async fn spool_write_failure_keeps_dirty_and_retries() {
        let path = temp_spool_path("retry");
        let temporary = path.with_extension("tmp");
        let _guard = TestPathGuard(vec![path.clone(), temporary.clone()]);
        fs::create_dir(&temporary).unwrap();
        let mut reporter = TrafficReporter::new(test_client(), true, path.to_str().unwrap());
        reporter.batches = vec![test_batch("a", 1, SpoolState::NotSent)];
        reporter.write_spool();
        reporter.writer.flush().await;
        assert!(
            reporter.spool_dirty,
            "a failed write must not clear spool_dirty"
        );
        assert!(!path.exists());

        fs::remove_dir(&temporary).unwrap();
        reporter.write_spool_if_dirty();
        reporter.writer.flush().await;
        // Dirty clears lazily once the writer acknowledges the snapshot.
        reporter.write_spool_if_dirty();
        assert!(!reporter.spool_dirty);
        let stored: SpoolFile = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(stored.batches[0].batch_id, "a");
        let _ = fs::remove_file(path);
    }

    #[tokio::test]
    async fn spool_replace_is_atomic_when_the_new_snapshot_fails() {
        let path = temp_spool_path("atomic");
        fs::write(&path, b"old-state").unwrap();
        // Occupy the temporary path with a directory so creating the temp file
        // fails; the previous spool must survive untouched.
        let temporary = path.with_extension("tmp");
        fs::create_dir(&temporary).unwrap();
        let writer = SpoolWriter::new();
        let batches = vec![test_batch("new", 1, SpoolState::NotSent)];
        writer.submit(snapshot_job(&path, 1, &batches));
        writer.flush().await;
        assert_eq!(
            fs::read(&path).unwrap(),
            b"old-state",
            "a failed replace must keep the previous spool file"
        );
        assert!(temporary.is_dir(), "the failed temp path is not a file");
        let _ = fs::remove_dir(&temporary);
        let _ = fs::remove_file(path);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn spool_files_are_private_and_leave_no_temp_file() {
        use std::os::unix::fs::PermissionsExt;
        let path = temp_spool_path("mode");
        let writer = SpoolWriter::new();
        let batches = vec![test_batch("mode", 1, SpoolState::NotSent)];
        writer.submit(snapshot_job(&path, 1, &batches));
        writer.flush().await;
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "spool must be private");
        assert!(
            !path.with_extension("tmp").exists(),
            "temp file must be renamed away"
        );
        writer.submit(SpoolJob::Delete {
            path: path.clone(),
            generation: 2,
        });
        writer.flush().await;
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn tracker_drain_waits_for_sessions() {
        let tracker = TaskTracker::new();
        tracker.spawn(async {
            sleep(Duration::from_millis(50)).await;
        });
        assert!(drain_tracker(&tracker, Duration::from_secs(1)).await);
    }

    #[tokio::test]
    async fn tracker_drain_times_out_then_force_cancel_finishes() {
        let tracker = TaskTracker::new();
        let token = CancellationToken::new();
        let child = token.clone();
        tracker.spawn(async move {
            tokio::select! {
                () = child.cancelled() => {}
                () = sleep(Duration::from_secs(30)) => {}
            }
        });
        assert!(!drain_tracker(&tracker, Duration::from_millis(50)).await);
        token.cancel();
        assert!(
            tokio::time::timeout(Duration::from_secs(1), tracker.wait())
                .await
                .is_ok()
        );
    }

    #[test]
    fn connection_estimate_uses_relay_buffer() {
        let runtime = RuntimeConfig::default();
        assert_eq!(estimate_connection_kib(&runtime), 32 * 3 + 32);
    }

    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering};

    /// Minimal panel mock: records request header blocks, answers 204 only
    /// when `respond` is set, otherwise keeps the socket open (black hole).
    struct MockPanel {
        addr: std::net::SocketAddr,
        headers: Arc<parking_lot::Mutex<Vec<String>>>,
        bodies: Arc<parking_lot::Mutex<Vec<Vec<u8>>>>,
        respond: Arc<AtomicBool>,
        hits: Arc<AtomicU64>,
        notify: Arc<tokio::sync::Notify>,
    }

    async fn spawn_mock_panel(respond_immediately: bool) -> MockPanel {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let headers: Arc<parking_lot::Mutex<Vec<String>>> =
            Arc::new(parking_lot::Mutex::new(Vec::new()));
        let bodies: Arc<parking_lot::Mutex<Vec<Vec<u8>>>> =
            Arc::new(parking_lot::Mutex::new(Vec::new()));
        let respond = Arc::new(AtomicBool::new(respond_immediately));
        let hits = Arc::new(AtomicU64::new(0));
        let notify = Arc::new(tokio::sync::Notify::new());
        let accept_headers = headers.clone();
        let accept_bodies = bodies.clone();
        let accept_respond = respond.clone();
        let accept_hits = hits.clone();
        let accept_notify = notify.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let headers = accept_headers.clone();
                let bodies = accept_bodies.clone();
                let respond = accept_respond.clone();
                let hits = accept_hits.clone();
                let notify = accept_notify.clone();
                tokio::spawn(async move {
                    use tokio::io::{AsyncReadExt, AsyncWriteExt};
                    let mut data = Vec::new();
                    let mut buffer = [0u8; 8192];
                    let header_end = loop {
                        match socket.read(&mut buffer).await {
                            Ok(0) | Err(_) => return,
                            Ok(read) => {
                                data.extend_from_slice(&buffer[..read]);
                                if let Some(position) =
                                    data.windows(4).position(|window| window == b"\r\n\r\n")
                                {
                                    break position + 4;
                                }
                            }
                        }
                    };
                    let header_text =
                        String::from_utf8_lossy(&data[..header_end]).to_ascii_lowercase();
                    let content_length = header_text
                        .lines()
                        .find_map(|line| line.strip_prefix("content-length:"))
                        .map(|value| value.trim().parse::<usize>().unwrap_or(0))
                        .unwrap_or(0);
                    while data.len() < header_end + content_length {
                        match socket.read(&mut buffer).await {
                            Ok(0) | Err(_) => return,
                            Ok(read) => data.extend_from_slice(&buffer[..read]),
                        }
                    }
                    headers.lock().push(header_text);
                    bodies
                        .lock()
                        .push(data[header_end..header_end + content_length].to_vec());
                    hits.fetch_add(1, AtomicOrdering::SeqCst);
                    notify.notify_waiters();
                    if respond.load(AtomicOrdering::SeqCst) {
                        let _ = socket
                            .write_all(
                                b"HTTP/1.1 204 No Content\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                            )
                            .await;
                    } else {
                        // Black hole: hold the connection without a response
                        // until the client goes away.
                        let _ = socket.read(&mut buffer).await;
                    }
                });
            }
        });
        MockPanel {
            addr,
            headers,
            bodies,
            respond,
            hits,
            notify,
        }
    }

    fn panel_client_for(addr: std::net::SocketAddr, timeout_secs: u64) -> PanelClient {
        PanelClient::new(
            &NodeConfig {
                api_host: format!("http://{addr}"),
                node_id: 1,
                api_key: "test".to_owned(),
                timeout: timeout_secs,
                retry_count: Some(0),
            },
            &RuntimeConfig::default(),
        )
        .unwrap()
    }

    fn batch_ids(panel: &MockPanel) -> Vec<String> {
        panel
            .headers
            .lock()
            .iter()
            .filter_map(|headers| {
                headers.lines().find_map(|line| {
                    line.strip_prefix("x-v2node-batch-id:")
                        .map(|value| value.trim().to_owned())
                })
            })
            .collect()
    }

    fn temp_spool_path(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("v2node-spool-{tag}-{}.json", Uuid::new_v4()))
    }

    #[tokio::test]
    async fn delivery_deadline_bounds_hanging_panel_and_never_leaves_sending() {
        let panel = spawn_mock_panel(false).await;
        let path = temp_spool_path("deadline");
        let mut reporter = TrafficReporter::new(
            panel_client_for(panel.addr, 30),
            true,
            path.to_str().unwrap(),
        );
        reporter.batches = vec![test_batch("hang-1", 1, SpoolState::NotSent)];
        let traffic = Arc::new(Mutex::new(reporter));

        let started = std::time::Instant::now();
        deliver_traffic_until(
            &traffic,
            tokio::time::Instant::now() + Duration::from_millis(300),
        )
        .await;
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "deadline must bound the hanging send: {:?}",
            started.elapsed()
        );
        {
            let reporter = traffic.lock().await;
            assert_eq!(reporter.batches.len(), 1);
            assert_eq!(reporter.batches[0].batch_id, "hang-1");
            assert_eq!(
                reporter.batches[0].state,
                SpoolState::Unknown,
                "a deadline-cut request must be replayable, not Sending"
            );
        }
        let writer = { traffic.lock().await.writer.clone() };
        writer.flush().await;
        let stored: SpoolFile = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(stored.batches[0].batch_id, "hang-1");
        assert_eq!(stored.batches[0].state, SpoolState::Unknown);
        assert_eq!(panel.hits.load(AtomicOrdering::SeqCst), 1);
        let _ = fs::remove_file(path);
    }

    #[tokio::test]
    async fn finish_traffic_bounds_shutdown_and_persists_unknown() {
        let panel = spawn_mock_panel(false).await;
        let path = temp_spool_path("finish");
        let mut reporter = TrafficReporter::new(
            panel_client_for(panel.addr, 30),
            true,
            path.to_str().unwrap(),
        );
        reporter.batches = vec![test_batch("shutdown-1", 1, SpoolState::NotSent)];
        let traffic = Arc::new(Mutex::new(reporter));

        let deadline = tokio::time::Instant::now() + Duration::from_millis(400);
        let started = std::time::Instant::now();
        finish_traffic(&traffic, deadline).await;
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "shutdown drain must respect the deadline: {:?}",
            started.elapsed()
        );
        let reporter = traffic.lock().await;
        assert!(
            reporter
                .batches
                .iter()
                .all(|batch| batch.state != SpoolState::Sending),
            "no Sending batch may survive shutdown"
        );
        assert_eq!(reporter.batches[0].state, SpoolState::Unknown);
        assert_eq!(reporter.batches[0].batch_id, "shutdown-1");
        drop(reporter);
        let stored: SpoolFile = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(stored.batches[0].state, SpoolState::Unknown);
        let _ = fs::remove_file(path);
    }

    #[tokio::test]
    async fn aborted_report_batch_replays_with_same_batch_id() {
        let panel = spawn_mock_panel(false).await;
        let path = temp_spool_path("replay");
        let mut reporter = TrafficReporter::new(
            panel_client_for(panel.addr, 30),
            true,
            path.to_str().unwrap(),
        );
        reporter.batches = vec![test_batch("replay-1", 1, SpoolState::NotSent)];
        let traffic = Arc::new(Mutex::new(reporter));

        // Simulate the report task being aborted mid-request.
        let task = {
            let traffic = traffic.clone();
            tokio::spawn(async move {
                deliver_traffic_until(
                    &traffic,
                    tokio::time::Instant::now() + Duration::from_secs(30),
                )
                .await;
            })
        };
        tokio::time::timeout(Duration::from_secs(2), panel.notify.notified())
            .await
            .expect("panel must receive the request");
        task.abort();
        let _ = task.await;

        // Config hot reload / stop requeues in-flight Sending batches.
        {
            let mut reporter = traffic.lock().await;
            reporter.requeue_sending();
            reporter.write_spool_if_dirty();
            assert_eq!(reporter.batches[0].state, SpoolState::Unknown);
            assert_eq!(reporter.batches[0].batch_id, "replay-1");
            // Simulate the retry backoff elapsing.
            reporter.batches[0].next_attempt_unix = 0;
        }

        panel.respond.store(true, AtomicOrdering::SeqCst);
        deliver_traffic_until(
            &traffic,
            tokio::time::Instant::now() + Duration::from_secs(3),
        )
        .await;
        assert!(
            traffic.lock().await.batches.is_empty(),
            "idempotent replay must succeed"
        );
        assert_eq!(
            batch_ids(&panel),
            vec!["replay-1".to_owned(), "replay-1".to_owned()],
            "retry must reuse the same batch id"
        );

        let writer = { traffic.lock().await.writer.clone() };
        writer.flush().await;
        assert!(
            !path.exists(),
            "a fully acknowledged batch removes the spool file"
        );
    }

    #[tokio::test]
    async fn residual_counters_are_flushed_once_and_spooled() {
        let state = NodeState::new();
        let known_uuid = Uuid::new_v4();
        let user = UserInfo {
            id: 7,
            uuid: known_uuid.to_string(),
            speed_limit: 0,
            device_limit: 0,
        };
        state.users.apply(vec![(
            known_uuid,
            UserEntry {
                uid: user.id,
                speed_limit: 0,
                device_limit: 0,
            },
        )]);
        state.counters.restore(known_uuid, 10, 20);
        // Counters for a user that is no longer in the user table must be
        // drained but not turned into a batch (apply_users already settled).
        let unknown_uuid = Uuid::new_v4();
        state.counters.restore(unknown_uuid, 5, 5);

        let path = temp_spool_path("counter-flush");
        let reporter = TrafficReporter::new(test_client(), true, path.to_str().unwrap());
        let traffic = Arc::new(Mutex::new(reporter));

        let (users, bytes) = flush_counters_to_reporter(&state, &traffic).await;
        assert_eq!((users, bytes), (1, 30));
        assert_eq!(state.counters.take(&known_uuid), (0, 0));
        assert_eq!(state.counters.take(&unknown_uuid), (0, 0));
        {
            let reporter = traffic.lock().await;
            assert_eq!(reporter.pending_bytes(), 30);
            assert_eq!(reporter.batches.len(), 1);
            let entry = &reporter.batches[0].entries[0];
            assert_eq!(entry.uid, 7);
            assert_eq!((entry.upload, entry.download), (10, 20));
        }
        // A second flush is a no-op: no double counting.
        assert_eq!(flush_counters_to_reporter(&state, &traffic).await, (0, 0));
        assert_eq!(traffic.lock().await.batches.len(), 1);

        let writer = { traffic.lock().await.writer.clone() };
        writer.flush().await;
        let stored: SpoolFile = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(stored.batches.len(), 1);
        assert_eq!(stored.batches[0].entries[0].uid, 7);
        let _ = fs::remove_file(path);
    }

    #[tokio::test]
    async fn merged_duplicate_uid_batches_send_the_summed_body() {
        let panel = spawn_mock_panel(true).await;
        let mut reporter = TrafficReporter::new(panel_client_for(panel.addr, 5), true, "");
        let mut left = test_batch("left", 7, SpoolState::NotSent);
        left.entries[0].upload = 10;
        left.entries[0].download = 20;
        let mut right = test_batch("right", 7, SpoolState::NotSent);
        right.entries[0].upload = 5;
        right.entries[0].download = 7;
        reporter.batches = vec![left, right];
        let traffic = Arc::new(Mutex::new(reporter));

        deliver_traffic_until(
            &traffic,
            tokio::time::Instant::now() + Duration::from_secs(3),
        )
        .await;
        assert!(traffic.lock().await.batches.is_empty());
        assert_eq!(panel.hits.load(AtomicOrdering::SeqCst), 1);
        let bodies = panel.bodies.lock();
        let body: serde_json::Value = serde_json::from_slice(&bodies[0]).unwrap();
        assert_eq!(
            body["7"],
            serde_json::json!([15, 27]),
            "the request body must carry the sum of both NotSent batches"
        );
    }

    #[tokio::test]
    async fn delivery_drains_five_thousand_users_in_one_pass() {
        let panel = spawn_mock_panel(true).await;
        let mut reporter = TrafficReporter::new(panel_client_for(panel.addr, 30), true, "");
        for uid in 0..5000 {
            reporter.add(uid, 1, 2);
        }
        let traffic = Arc::new(Mutex::new(reporter));

        deliver_traffic_until(
            &traffic,
            tokio::time::Instant::now() + Duration::from_secs(30),
        )
        .await;

        {
            let reporter = traffic.lock().await;
            assert!(reporter.pending.is_empty());
            assert!(
                reporter.batches.is_empty(),
                "10 batches from 5000 users must drain in one pass"
            );
        }
        assert_eq!(
            panel.hits.load(AtomicOrdering::SeqCst),
            10,
            "the old 8-batch cap would leave 2 batches queued"
        );
        let bodies = panel.bodies.lock();
        assert_eq!(bodies.len(), 10);
        let mut users = HashSet::new();
        for body in bodies.iter() {
            let json: serde_json::Value = serde_json::from_slice(body).unwrap();
            for key in json.as_object().unwrap().keys() {
                users.insert(key.parse::<i32>().unwrap());
            }
        }
        assert_eq!(users.len(), 5000, "all users must be reported exactly once");
    }

    #[tokio::test]
    async fn delivery_stops_after_first_retryable_failure_with_large_backlog() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicU64::new(0));
        let fail = Arc::new(AtomicBool::new(true));
        let server_hits = hits.clone();
        let server_fail = fail.clone();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let hits = server_hits.clone();
                let fail = server_fail.clone();
                tokio::spawn(async move {
                    let mut buffer = [0u8; 8192];
                    let _ = socket.read(&mut buffer).await;
                    hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let status = if fail.load(std::sync::atomic::Ordering::SeqCst) {
                        "429 Too Many Requests"
                    } else {
                        "204 No Content"
                    };
                    let response = format!(
                        "HTTP/1.1 {status}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                });
            }
        });

        let mut reporter = TrafficReporter::new(panel_client_for(addr, 30), true, "");
        for uid in 0..5000 {
            reporter.add(uid, 1, 2);
        }
        let traffic = Arc::new(Mutex::new(reporter));

        deliver_traffic_until(
            &traffic,
            tokio::time::Instant::now() + Duration::from_secs(30),
        )
        .await;
        {
            let reporter = traffic.lock().await;
            assert!(reporter.pending.is_empty());
            assert_eq!(
                reporter.batches.len(),
                10,
                "the 429 pass must stop after the first failed batch"
            );
            assert!(
                reporter
                    .batches
                    .iter()
                    .all(|batch| batch.state == SpoolState::NotSent),
                "failed and untouched batches stay retryable"
            );
            assert!(
                reporter.batches[0].next_attempt_unix > now_unix(),
                "the failed batch must carry a retry backoff"
            );
        }
        assert_eq!(
            hits.load(AtomicOrdering::SeqCst),
            1,
            "a retryable failure must end the pass instead of walking the backlog"
        );

        // Panel recovers: the next pass drains the backlog, including the
        // previously failed batch once its backoff has elapsed.
        fail.store(false, AtomicOrdering::SeqCst);
        {
            let mut reporter = traffic.lock().await;
            for batch in &mut reporter.batches {
                batch.next_attempt_unix = 0;
            }
        }
        deliver_traffic_until(
            &traffic,
            tokio::time::Instant::now() + Duration::from_secs(30),
        )
        .await;
        assert!(traffic.lock().await.batches.is_empty());
        assert_eq!(hits.load(AtomicOrdering::SeqCst), 11);
        server.abort();
    }

    #[tokio::test]
    async fn spool_write_failure_blocks_the_send() {
        let panel = spawn_mock_panel(true).await;
        let path = temp_spool_path("send-barrier");
        let temporary = path.with_extension("tmp");
        let _guard = TestPathGuard(vec![path.clone(), temporary.clone()]);
        fs::create_dir(&temporary).unwrap();

        let mut reporter = TrafficReporter::new(
            panel_client_for(panel.addr, 5),
            true,
            path.to_str().unwrap(),
        );
        reporter.batches = vec![test_batch("b1", 1, SpoolState::NotSent)];
        let traffic = Arc::new(Mutex::new(reporter));

        deliver_traffic_until(
            &traffic,
            tokio::time::Instant::now() + Duration::from_secs(5),
        )
        .await;
        {
            let reporter = traffic.lock().await;
            assert_eq!(
                panel.hits.load(AtomicOrdering::SeqCst),
                0,
                "a batch whose Sending snapshot failed to reach disk must not be sent"
            );
            assert_eq!(reporter.batches.len(), 1);
            assert_eq!(reporter.batches[0].state, SpoolState::NotSent);
            assert_eq!(
                reporter.batches[0].next_attempt_unix, 0,
                "an abandoned send must remain immediately retryable"
            );
            assert!(reporter.spool_dirty, "failed spool state must stay dirty");
        }

        fs::remove_dir(&temporary).unwrap();
        deliver_traffic_until(
            &traffic,
            tokio::time::Instant::now() + Duration::from_secs(5),
        )
        .await;
        assert!(traffic.lock().await.batches.is_empty());
        assert_eq!(panel.hits.load(AtomicOrdering::SeqCst), 1);
    }

    #[test]
    fn requeued_sending_without_idempotency_is_not_replayed() {
        let mut reporter = TrafficReporter::new(test_client(), false, "");
        let mut batch = test_batch("x", 1, SpoolState::Sending);
        batch.unknown_since_unix = now_unix();
        reporter.batches = vec![batch];
        reporter.requeue_sending();
        assert_eq!(reporter.batches[0].state, SpoolState::Unknown);
        assert!(reporter.take_next_outgoing(now_unix()).is_none());
        assert!(
            reporter.batches.is_empty(),
            "without idempotency the unknown batch keeps the drop semantics"
        );
    }

    #[tokio::test]
    async fn deliver_releases_lock_and_backs_off_on_429() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // Minimal HTTP server: 429 on the first request, then 204.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let hits_server = hits.clone();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let hits = hits_server.clone();
                tokio::spawn(async move {
                    let mut buffer = [0u8; 8192];
                    let _ = socket.read(&mut buffer).await;
                    let count = hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let status = if count == 0 {
                        "429 Too Many Requests"
                    } else {
                        "204 No Content"
                    };
                    let response = format!(
                        "HTTP/1.1 {status}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                });
            }
        });
        let client = PanelClient::new(
            &NodeConfig {
                api_host: format!("http://{addr}"),
                node_id: 1,
                api_key: "test".to_owned(),
                timeout: 5,
                retry_count: Some(0),
            },
            &RuntimeConfig::default(),
        )
        .unwrap();
        let mut reporter = TrafficReporter::new(client, true, "");
        reporter.batches = vec![test_batch("b1", 1, SpoolState::NotSent)];
        let traffic = Arc::new(Mutex::new(reporter));

        deliver_traffic(&traffic).await;
        {
            // The reporter lock must be available immediately after the send.
            let reporter = traffic.lock().await;
            assert_eq!(reporter.batches.len(), 1);
            assert_eq!(reporter.batches[0].state, SpoolState::NotSent);
            assert!(
                reporter.batches[0].next_attempt_unix > now_unix(),
                "429 must schedule a retry backoff"
            );
        }
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);
        {
            let mut reporter = traffic.lock().await;
            reporter.batches[0].next_attempt_unix = 0;
        }
        deliver_traffic(&traffic).await;
        let reporter = traffic.lock().await;
        assert!(reporter.batches.is_empty(), "retry must succeed after 204");
        drop(reporter);
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 2);
        server.abort();
    }
}
