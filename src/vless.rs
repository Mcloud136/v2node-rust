use anyhow::{Context, Result, anyhow, bail};
use futures::stream::{FuturesUnordered, StreamExt};
use parking_lot::Mutex as ParkingMutex;
use std::{
    collections::{HashMap, VecDeque},
    net::{IpAddr, SocketAddr, ToSocketAddrs},
    pin::Pin,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    task::{Context as TaskContext, Poll},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf},
    net::{TcpStream, UdpSocket},
    sync::Semaphore,
    time::{sleep, timeout, timeout_at},
};
use tokio_util::sync::CancellationToken;
use tracing::debug;
use uuid::Uuid;

use crate::{
    buffers::PooledBuffer,
    config::RuntimeConfig,
    encryption::EncryptionServer,
    panel::NodeInfo,
    state::{NodeState, RateBucket, TrafficStorage, UserEntry},
};

pub struct VlessContext {
    pub state: Arc<NodeState>,
    pub runtime: Arc<RuntimeConfig>,
    #[allow(dead_code)]
    pub node: Arc<NodeInfo>,
    pub encryption: Option<Arc<EncryptionServer>>,
    pub cancel: CancellationToken,
    /// Process-local DNS cache shared by TCP and UDP target resolution.
    pub dns: DnsCache,
}

static ACTIVITY_EPOCH: OnceLock<Instant> = OnceLock::new();

fn activity_millis() -> u64 {
    ACTIVITY_EPOCH
        .get_or_init(Instant::now)
        .elapsed()
        .as_millis() as u64
}

struct Activity {
    last_ms: AtomicU64,
}

impl Activity {
    fn new() -> Self {
        Self {
            last_ms: AtomicU64::new(activity_millis()),
        }
    }

    fn touch(&self) {
        self.last_ms.store(activity_millis(), Ordering::Relaxed);
    }

    fn elapsed(&self) -> Duration {
        Duration::from_millis(
            activity_millis().saturating_sub(self.last_ms.load(Ordering::Relaxed)),
        )
    }
}

pub async fn serve<S>(
    stream: S,
    early_data: Option<Vec<u8>>,
    client_ip: IpAddr,
    context: Arc<VlessContext>,
) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    serve_with_options(stream, early_data, client_ip, context, true, true).await
}

pub async fn serve_with_options<S>(
    stream: S,
    early_data: Option<Vec<u8>>,
    client_ip: IpAddr,
    context: Arc<VlessContext>,
    allow_udp: bool,
    report_online: bool,
) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let stream = PrefixedIo::new(stream, early_data.unwrap_or_default());
    if let Some(encryption) = context.encryption.as_ref() {
        let handshake_timeout =
            Duration::from_secs(context.runtime.vless_handshake_timeout_secs.max(1));
        let (app, pump) = timeout(handshake_timeout, encryption.handshake(stream))
            .await
            .map_err(|_| anyhow!("VLESS encryption handshake timeout"))?
            .context("VLESS encryption handshake")?;
        let result = serve_plain(app, client_ip, context.clone(), allow_udp, report_online).await;
        let drain = Duration::from_secs(context.runtime.drain_timeout_secs.max(1));
        let mut pump = pump;
        // Authentication/handshake failures have no tail to drain; give the
        // pump a short Close window and abort so the connection permit is not
        // held for the full `DrainTimeoutSecs`.
        if result.is_err() {
            let _ = timeout(Duration::from_millis(250), &mut pump).await;
            pump.abort();
            return result;
        }
        if timeout(drain, &mut pump).await.is_err() {
            pump.abort();
        }
        result
    } else {
        serve_plain(stream, client_ip, context, allow_udp, report_online).await
    }
}

async fn serve_plain<S>(
    stream: S,
    client_ip: IpAddr,
    context: Arc<VlessContext>,
    allow_udp: bool,
    report_online: bool,
) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut reader, mut writer) = tokio::io::split(stream);
    let handshake_timeout =
        Duration::from_secs(context.runtime.vless_handshake_timeout_secs.max(1));
    let (uuid, user, command, port, address) =
        timeout(handshake_timeout, read_vless_request(&mut reader, &context))
            .await
            .map_err(|_| anyhow!("VLESS handshake timeout"))??;

    // Default sidecar mode only sees the loopback peer and skips IP-based
    // device tracking. Fallback mode passes a trusted PROXY source IP and
    // enables the normal limiter/online path.
    let same_ip_active = report_online && context.state.links.has_ip(uuid, client_ip);
    if report_online
        && !same_ip_active
        && !context
            .state
            .limiter
            .check_and_register(uuid, user.uid, client_ip, user.device_limit)
    {
        bail!("device limit exceeded for user {}", user.uid);
    }

    let link_token = context.cancel.child_token();
    let _registration =
        context
            .state
            .links
            .register(uuid, link_token.clone(), report_online.then_some(client_ip));
    let bucket = context.state.limiter.bucket_for(uuid, user.speed_limit);

    match command {
        1 => {
            writer.write_all(&[0u8, 0u8]).await?;
            writer.flush().await?;
            debug!(
                user = user.uid,
                client_ip = %client_ip,
                command,
                %address,
                port,
                "VLESS request accepted"
            );
            relay_tcp(
                &mut reader,
                &mut writer,
                uuid,
                address,
                port,
                &context,
                bucket,
                link_token,
            )
            .await
        }
        2 if allow_udp => {
            relay_udp(
                &mut reader,
                &mut writer,
                uuid,
                user.uid,
                address,
                port,
                &context,
                bucket,
                link_token,
            )
            .await
        }
        2 => bail!("VLESS UDP is not supported on the XHTTP bridge"),
        other => bail!("unsupported VLESS command {other}"),
    }
}

impl std::fmt::Display for TargetAddress {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Ip(ip) => write!(formatter, "{ip}"),
            Self::Domain(domain) => write!(formatter, "{domain}"),
        }
    }
}

enum TargetAddress {
    Ip(IpAddr),
    Domain(String),
}

async fn read_vless_request<R: AsyncRead + Unpin>(
    reader: &mut R,
    context: &VlessContext,
) -> Result<(Uuid, UserEntry, u8, u16, TargetAddress)> {
    // The fixed VLESS header is 22 bytes (ver + uuid + addon_len + cmd + port +
    // address type). Read it in one syscall/await instead of six.
    const FIXED_HEADER: usize = 22;
    let mut header = [0u8; FIXED_HEADER];
    reader
        .read_exact(&mut header)
        .await
        .context("read VLESS header")?;
    let version = header[0];
    if version != 0 {
        bail!("unsupported VLESS version {version}");
    }
    let mut id = [0u8; 16];
    id.copy_from_slice(&header[1..17]);
    let uuid = Uuid::from_bytes(id);
    let user = context
        .state
        .users
        .get(&uuid)
        .ok_or_else(|| anyhow!("invalid VLESS user"))?;
    let addon_len = header[17];
    if addon_len != 0 {
        bail!("VLESS addons/flow are not supported in M1");
    }
    let command = header[18];
    let port = u16::from_be_bytes([header[19], header[20]]);
    let address = read_address(reader, header[21]).await?;
    Ok((uuid, user, command, port, address))
}

async fn read_address<R: AsyncRead + Unpin>(reader: &mut R, kind: u8) -> Result<TargetAddress> {
    match kind {
        1 => {
            let mut bytes = [0u8; 4];
            reader.read_exact(&mut bytes).await?;
            Ok(TargetAddress::Ip(IpAddr::from(bytes)))
        }
        2 => {
            let length = reader.read_u8().await? as usize;
            if length == 0 {
                bail!("empty VLESS domain");
            }
            let mut bytes = vec![0u8; length];
            reader.read_exact(&mut bytes).await?;
            Ok(TargetAddress::Domain(String::from_utf8(bytes)?))
        }
        3 => {
            let mut bytes = [0u8; 16];
            reader.read_exact(&mut bytes).await?;
            Ok(TargetAddress::Ip(IpAddr::from(bytes)))
        }
        other => bail!("unsupported VLESS address type {other}"),
    }
}

/// Default capacity of the process-local DNS cache.
const DNS_CACHE_CAPACITY: usize = 4096;
/// Negative results (lookup failure / all-private answers) are cached briefly.
const DNS_NEGATIVE_TTL: Duration = Duration::from_secs(5);
/// RFC 8305 staging delay: launch the next address candidate after 300 ms or
/// as soon as the previous attempt fails, whichever comes first.
const HAPPY_EYEBALLS_DELAY: Duration = Duration::from_millis(300);
/// Cap on concurrent OS resolver threads (`getaddrinfo`). Unique-domain
/// storms used to fill all 512 tokio blocking threads; the semaphore permit is
/// moved into the blocking task so cancelling the caller at its deadline does
/// not release the slot while `getaddrinfo` is still running.
const DNS_LOOKUP_CONCURRENCY: usize = 64;
static DNS_LOOKUPS: OnceLock<Arc<Semaphore>> = OnceLock::new();

fn dns_lookup_semaphore() -> &'static Arc<Semaphore> {
    DNS_LOOKUPS.get_or_init(|| Arc::new(Semaphore::new(DNS_LOOKUP_CONCURRENCY)))
}

/// Resolve a domain on the blocking pool behind the shared lookup semaphore.
async fn lookup_host_limited(domain: &str, port: u16) -> std::io::Result<Vec<SocketAddr>> {
    let domain = domain.to_owned();
    run_bounded_lookup(dns_lookup_semaphore().clone(), move || {
        (domain.as_str(), port)
            .to_socket_addrs()
            .map(|addrs| addrs.collect())
    })
    .await
}

/// Run `work` on the blocking pool while holding one semaphore permit. The
/// permit lives inside the blocking closure, so dropping the caller future
/// (timeout/cancel) cannot admit a replacement resolver thread early.
async fn run_bounded_lookup<F, T>(semaphore: Arc<Semaphore>, work: F) -> std::io::Result<T>
where
    F: FnOnce() -> std::io::Result<T> + Send + 'static,
    T: Send + 'static,
{
    let permit = semaphore
        .acquire_owned()
        .await
        .map_err(std::io::Error::other)?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        work()
    })
    .await
    .map_err(std::io::Error::other)?
}

/// In-process DNS cache for VLESS target lookups (P1-2).
///
/// * Positive entries honour `Runtime.DnsCacheTtlSecs` (0 disables the cache).
/// * Negative entries live for [`DNS_NEGATIVE_TTL`].
/// * Only results that pass `is_public_target` (or all results when private
///   targets are allowed) are cached.
/// * Connection failures invalidate the entry immediately, so a cached bad
///   address cannot stick for the full TTL.
/// * The cache is owned by one `VlessContext`. Runtime changes (including
///   `AllowPrivateTargets`) always build a fresh context with a fresh cache,
///   so a single cache instance never mixes public/private filter policies;
///   the key intentionally stays `(domain, port)`.
#[derive(Clone)]
pub struct DnsCache {
    inner: Arc<ParkingMutex<DnsCacheInner>>,
}

struct DnsCacheInner {
    entries: HashMap<(String, u16), DnsEntry>,
    capacity: usize,
    clock: u64,
}

#[derive(Clone)]
enum DnsEntryValue {
    Resolved(Arc<Vec<SocketAddr>>),
    /// The resolver itself failed or timed out (distinct from a private-IP
    /// rejection so log messages stay actionable).
    LookupFailed,
    /// The name resolved, but every address was rejected as private.
    PrivateOnly,
}

struct DnsEntry {
    value: DnsEntryValue,
    expires: Instant,
    last_used: u64,
}

impl Default for DnsCache {
    fn default() -> Self {
        Self::with_capacity(DNS_CACHE_CAPACITY)
    }
}

impl DnsCache {
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            inner: Arc::new(ParkingMutex::new(DnsCacheInner {
                entries: HashMap::new(),
                capacity,
                clock: 0,
            })),
        }
    }

    fn get(&self, key: &(String, u16), now: Instant) -> Option<DnsEntryValue> {
        let mut inner = self.inner.lock();
        inner.clock = inner.clock.wrapping_add(1);
        let clock = inner.clock;
        match inner.entries.get_mut(key) {
            Some(entry) if entry.expires > now => {
                entry.last_used = clock;
                Some(entry.value.clone())
            }
            Some(_) => {
                inner.entries.remove(key);
                None
            }
            None => None,
        }
    }

    fn insert(&self, key: (String, u16), value: DnsEntryValue, ttl: Duration, now: Instant) {
        let mut inner = self.inner.lock();
        if inner.entries.len() >= inner.capacity && !inner.entries.contains_key(&key) {
            // O(capacity) eviction scan; capacity is 4096 and inserts are rare.
            if let Some(oldest) = inner
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| key.clone())
            {
                inner.entries.remove(&oldest);
            }
        }
        inner.clock = inner.clock.wrapping_add(1);
        let last_used = inner.clock;
        inner.entries.insert(
            key,
            DnsEntry {
                value,
                expires: now + ttl.max(Duration::from_millis(1)),
                last_used,
            },
        );
    }

    /// Drop the entry for a domain after a connection failure.
    pub fn invalidate(&self, domain: &str, port: u16) {
        self.inner.lock().entries.remove(&(domain.to_owned(), port));
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.inner.lock().entries.len()
    }
}

async fn resolve_targets(
    address: &TargetAddress,
    port: u16,
    context: &VlessContext,
    deadline: tokio::time::Instant,
) -> Result<Vec<SocketAddr>> {
    let allow_private = context.runtime.allow_private_targets;
    match address {
        TargetAddress::Ip(ip) => {
            if allow_private || is_public_target(*ip) {
                Ok(vec![SocketAddr::new(*ip, port)])
            } else {
                bail!("target {address}:{port} is private or unavailable")
            }
        }
        TargetAddress::Domain(domain) => {
            let ttl_secs = context.runtime.dns_cache_ttl_secs;
            let ttl = (ttl_secs > 0).then(|| Duration::from_secs(ttl_secs));
            resolve_domain_cached(
                &context.dns,
                ttl,
                domain,
                port,
                allow_private,
                deadline,
                || lookup_host_limited(domain.as_str(), port),
            )
            .await
        }
    }
}

/// Cache-aware domain resolution with an injectable lookup for tests.
async fn resolve_domain_cached<F, Fut, I>(
    cache: &DnsCache,
    ttl: Option<Duration>,
    domain: &str,
    port: u16,
    allow_private: bool,
    deadline: tokio::time::Instant,
    lookup: F,
) -> Result<Vec<SocketAddr>>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = std::io::Result<I>>,
    I: IntoIterator<Item = SocketAddr>,
{
    let key = (domain.to_owned(), port);
    if ttl.is_some()
        && let Some(hit) = cache.get(&key, Instant::now())
    {
        return match hit {
            DnsEntryValue::Resolved(addrs) if !addrs.is_empty() => Ok(addrs.as_ref().clone()),
            DnsEntryValue::Resolved(_) | DnsEntryValue::PrivateOnly => {
                bail!("target {domain}:{port} is private or unavailable")
            }
            DnsEntryValue::LookupFailed => {
                bail!("DNS lookup for {domain} failed recently; retry later")
            }
        };
    }
    let addrs = match timeout_at(deadline, lookup()).await {
        Ok(Ok(addrs)) => addrs,
        Ok(Err(error)) => {
            if ttl.is_some() {
                cache.insert(
                    key,
                    DnsEntryValue::LookupFailed,
                    DNS_NEGATIVE_TTL,
                    Instant::now(),
                );
            }
            return Err(error).with_context(|| format!("DNS lookup failed for {domain}"));
        }
        Err(_) => {
            if ttl.is_some() {
                cache.insert(
                    key,
                    DnsEntryValue::LookupFailed,
                    DNS_NEGATIVE_TTL,
                    Instant::now(),
                );
            }
            bail!("DNS lookup timeout for {domain}");
        }
    };
    let public: Vec<SocketAddr> = addrs
        .into_iter()
        .filter(|target| allow_private || is_public_target(target.ip()))
        .collect();
    if let Some(ttl) = ttl {
        let value = if public.is_empty() {
            DnsEntryValue::PrivateOnly
        } else {
            DnsEntryValue::Resolved(Arc::new(public.clone()))
        };
        cache.insert(key, value, ttl, Instant::now());
    }
    if public.is_empty() {
        bail!("target {domain}:{port} is private or unavailable");
    }
    Ok(public)
}

/// Interleave IPv6/IPv4 candidates starting with the family of the first
/// resolved address (RFC 8305 style).
fn interleave_families(addrs: &[SocketAddr]) -> Vec<SocketAddr> {
    if addrs.len() <= 1 {
        return addrs.to_vec();
    }
    let first_v6 = addrs[0].is_ipv6();
    let mut v6: VecDeque<SocketAddr> = addrs
        .iter()
        .filter(|addr| addr.is_ipv6())
        .copied()
        .collect();
    let mut v4: VecDeque<SocketAddr> = addrs
        .iter()
        .filter(|addr| addr.is_ipv4())
        .copied()
        .collect();
    let mut ordered = Vec::with_capacity(addrs.len());
    let mut take_v6 = first_v6;
    while !v6.is_empty() || !v4.is_empty() {
        let pick = if take_v6 {
            v6.pop_front().or_else(|| v4.pop_front())
        } else {
            v4.pop_front().or_else(|| v6.pop_front())
        };
        if let Some(addr) = pick {
            ordered.push(addr);
        }
        take_v6 = !take_v6;
    }
    ordered
}

/// Boxed per-address connect attempt raced by [`connect_happy`].
type ConnectAttempt = std::pin::Pin<
    Box<dyn std::future::Future<Output = (SocketAddr, std::io::Result<TcpStream>)> + Send>,
>;

/// Race address candidates: the first starts immediately, others every
/// [`HAPPY_EYEBALLS_DELAY`] or as soon as a previous attempt fails. The whole
/// operation shares one deadline (the configured connect timeout), so N
/// addresses no longer cost N × timeout.
async fn connect_happy(
    targets: &[SocketAddr],
    deadline: tokio::time::Instant,
) -> Result<TcpStream> {
    let ordered = interleave_families(targets);
    if ordered.is_empty() {
        bail!("no usable address");
    }
    let mut in_flight: FuturesUnordered<ConnectAttempt> = FuturesUnordered::new();
    let mut next = 0usize;
    let mut last_error: Option<anyhow::Error> = None;
    let delay = tokio::time::sleep(Duration::ZERO);
    tokio::pin!(delay);
    loop {
        if in_flight.is_empty() && next >= ordered.len() {
            return Err(last_error.unwrap_or_else(|| anyhow!("no usable address")));
        }
        let can_launch = next < ordered.len();
        let mut launch = false;
        if in_flight.is_empty() {
            tokio::select! {
                () = &mut delay, if can_launch => {
                    launch = true;
                }
                () = tokio::time::sleep_until(deadline) => {
                    return Err(last_error.unwrap_or_else(|| anyhow!("TCP connect timeout")));
                }
            }
        } else {
            tokio::select! {
                result = in_flight.next() => {
                    if let Some((target, result)) = result {
                        match result {
                            Ok(stream) => return Ok(stream),
                            Err(error) => {
                                // Failover: start the next candidate immediately.
                                debug!(%target, %error, "tcp connect attempt failed");
                                last_error = Some(anyhow!("connect {target}: {error}"));
                                launch = true;
                            }
                        }
                    }
                }
                () = &mut delay, if can_launch => {
                    launch = true;
                }
                () = tokio::time::sleep_until(deadline) => {
                    return Err(last_error.unwrap_or_else(|| anyhow!("TCP connect timeout")));
                }
            }
        }
        if launch && next < ordered.len() {
            let target = ordered[next];
            next += 1;
            // Admission log for the race: lets diagnostics prove which
            // addresses were attempted (including a blackholed first address).
            debug!(%target, "tcp connect attempt");
            in_flight.push(Box::pin(async move {
                let result = TcpStream::connect(target).await;
                (target, result)
            }));
            if next < ordered.len() {
                delay
                    .as_mut()
                    .reset(tokio::time::Instant::now() + HAPPY_EYEBALLS_DELAY);
            }
        }
    }
}

fn is_public_target(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_multicast()
                || v4.is_unspecified()
                || v4.is_documentation()
                || v4.octets()[0] == 0
                || (v4.octets()[0] == 100 && (v4.octets()[1] & 0xc0) == 64))
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_public_target(IpAddr::V4(v4));
            }
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_unique_local()
                || v6.is_unicast_link_local()
                || v6.is_multicast())
        }
    }
}

/// Resolve and connect to a VLESS target under one shared connect budget.
///
/// A failed connection for a domain target invalidates the DNS cache entry
/// immediately so a stale/bad address cannot stick for the full TTL.
async fn open_target_connection(
    address: &TargetAddress,
    port: u16,
    context: &VlessContext,
) -> Result<TcpStream> {
    let budget = Duration::from_secs(context.runtime.tcp_connect_timeout_secs);
    let deadline = tokio::time::Instant::now() + budget;
    let targets = resolve_targets(address, port, context, deadline).await?;
    match connect_happy(&targets, deadline).await {
        Ok(stream) => {
            stream.set_nodelay(true).ok();
            Ok(stream)
        }
        Err(error) => {
            if let TargetAddress::Domain(domain) = address {
                context.dns.invalidate(domain, port);
            }
            Err(error)
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn relay_tcp<R, W>(
    reader: &mut R,
    writer: &mut W,
    uuid: Uuid,
    address: TargetAddress,
    port: u16,
    context: &Arc<VlessContext>,
    bucket: Option<Arc<RateBucket>>,
    token: CancellationToken,
) -> Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let stream = open_target_connection(&address, port, context.as_ref()).await?;
    let (mut outbound_reader, mut outbound_writer) = stream.into_split();
    let storage = context.state.counters.storage(uuid);
    let idle_secs = context.runtime.connection_idle_timeout_secs;
    let activity = (idle_secs > 0).then(|| Arc::new(Activity::new()));
    let up = pump(
        reader,
        &mut outbound_writer,
        storage.as_ref(),
        Direction::Up,
        bucket.as_deref(),
        &token,
        context.runtime.relay_buffer_size,
        activity.as_deref(),
    );
    let down = pump(
        &mut outbound_reader,
        writer,
        storage.as_ref(),
        Direction::Down,
        bucket.as_deref(),
        &token,
        context.runtime.relay_buffer_size,
        activity.as_deref(),
    );
    let watchdog = activity.as_ref().map(|watchdog_activity| {
        let watchdog_activity = Arc::clone(watchdog_activity);
        let watchdog_token = token.clone();
        tokio::spawn(async move {
            let interval = Duration::from_secs((idle_secs / 2).clamp(1, 30));
            loop {
                tokio::select! {
                    () = watchdog_token.cancelled() => break,
                    () = sleep(interval) => {
                        let idle = watchdog_activity.elapsed();
                        if idle >= Duration::from_secs(idle_secs) {
                            watchdog_token.cancel();
                            break;
                        }
                    }
                }
            }
        })
    });
    tokio::pin!(up, down);
    let drain = Duration::from_secs(context.runtime.drain_timeout_secs.max(1));
    let first = tokio::select! {
        result = &mut up => Some((true, result)),
        result = &mut down => Some((false, result)),
        () = token.cancelled() => None,
    };
    let result = match first {
        None => Ok(()),
        Some((true, Ok(PumpEnd::Eof))) => {
            let _ = timeout(drain, &mut down).await;
            Ok(())
        }
        Some((false, Ok(PumpEnd::Eof))) => {
            let _ = timeout(drain, &mut up).await;
            Ok(())
        }
        Some((_, Ok(_))) => Ok(()),
        Some((_, Err(error))) => Err(error),
    };
    if let Some(watchdog) = watchdog {
        watchdog.abort();
    }
    result
}

#[derive(Clone, Copy)]
enum Direction {
    Up,
    Down,
}

enum PumpEnd {
    Eof,
    Cancelled,
}

#[allow(clippy::too_many_arguments)]
async fn pump<R, W>(
    reader: &mut R,
    writer: &mut W,
    storage: &TrafficStorage,
    direction: Direction,
    bucket: Option<&RateBucket>,
    token: &CancellationToken,
    buffer_size: usize,
    activity: Option<&Activity>,
) -> Result<PumpEnd>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut buffer = PooledBuffer::acquire(buffer_size.max(1024));
    loop {
        let read = tokio::select! {
            () = token.cancelled() => return Ok(PumpEnd::Cancelled),
            result = reader.read(&mut buffer) => {
                match result {
                    Ok(0) => {
                        let _ = writer.shutdown().await;
                        return Ok(PumpEnd::Eof);
                    }
                    Ok(n) => n,
                    Err(error) => return Err(error.into()),
                }
            }
        };
        if let Some(activity) = activity {
            activity.touch();
        }
        if let Some(bucket) = bucket {
            bucket.acquire(read).await;
        }
        match direction {
            Direction::Up => storage.up.fetch_add(read as u64, Ordering::Relaxed),
            Direction::Down => storage.down.fetch_add(read as u64, Ordering::Relaxed),
        };
        tokio::select! {
            () = token.cancelled() => return Ok(PumpEnd::Cancelled),
            result = writer.write_all(&buffer[..read]) => result?,
        }
    }
}

struct UdpSession {
    socket: Arc<UdpSocket>,
    target: SocketAddr,
    uid: i32,
    started: Instant,
    write_timeout: Duration,
}

fn udp_fail(
    uid: i32,
    target: &dyn std::fmt::Display,
    phase: &str,
    error_kind: &str,
    started: Instant,
    error: &dyn std::fmt::Display,
) -> anyhow::Error {
    tracing::warn!(
        user = uid,
        target = %target,
        phase,
        error_kind,
        elapsed_ms = started.elapsed().as_millis(),
        error = %error,
        "UDP relay failed"
    );
    anyhow!("UDP {phase} failed for {target}: {error}")
}

#[allow(clippy::too_many_arguments)]
async fn relay_udp<R, W>(
    reader: &mut R,
    writer: &mut W,
    uuid: Uuid,
    uid: i32,
    address: TargetAddress,
    port: u16,
    context: &Arc<VlessContext>,
    bucket: Option<Arc<RateBucket>>,
    token: CancellationToken,
) -> Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let started = Instant::now();
    let target_text = format!("{address}:{port}");
    let budget = Duration::from_secs(context.runtime.tcp_connect_timeout_secs);
    let deadline = tokio::time::Instant::now() + budget;
    let targets = resolve_targets(&address, port, context.as_ref(), deadline)
        .await
        .map_err(|error| udp_fail(uid, &target_text, "resolve", "resolve", started, &error))?;
    let target = targets
        .iter()
        .find(|target| target.is_ipv4())
        .or_else(|| targets.first())
        .copied()
        .ok_or_else(|| {
            udp_fail(
                uid,
                &target_text,
                "resolve",
                "no_address",
                started,
                &"no usable address",
            )
        })?;
    let bind = if target.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    };
    let socket = UdpSocket::bind(bind)
        .await
        .map_err(|error| udp_fail(uid, &target, "bind", "bind", started, &error))?;
    socket
        .connect(target)
        .await
        .map_err(|error| udp_fail(uid, &target, "connect", "connect", started, &error))?;
    let session = Arc::new(UdpSession {
        socket: Arc::new(socket),
        target,
        uid,
        started,
        write_timeout: Duration::from_secs(context.runtime.drain_timeout_secs.max(1)),
    });

    // VLESS has no setup-error frame. Delay the success response until the UDP
    // socket is ready so clients can distinguish EOF-before-success from ACL or
    // network failure instead of seeing a false success followed by immediate EOF.
    let response = async {
        writer.write_all(&[0u8, 0u8]).await?;
        writer.flush().await
    };
    timeout(session.write_timeout, response)
        .await
        .map_err(|_| {
            udp_fail(
                uid,
                &target,
                "response_write",
                "timeout",
                started,
                &"VLESS success response write timeout",
            )
        })?
        .map_err(|error| udp_fail(uid, &target, "response_write", "write", started, &error))?;

    debug!(
        user = uid,
        target = %target,
        phase = "ready",
        elapsed_ms = started.elapsed().as_millis(),
        "UDP relay ready"
    );
    let storage = context.state.counters.storage(uuid);
    let activity = Arc::new(Activity::new());
    let up = udp_up(
        reader,
        &session,
        &storage,
        bucket.as_deref(),
        &token,
        &activity,
    );
    let down = udp_down(
        &session,
        writer,
        &storage,
        bucket.as_deref(),
        &token,
        &activity,
    );
    let idle_secs = context.runtime.udp_idle_timeout_secs.max(1);
    let watchdog_activity = activity.clone();
    let watchdog_token = token.clone();
    let watchdog = tokio::spawn(async move {
        let interval = Duration::from_secs((idle_secs / 2).clamp(1, 30));
        loop {
            tokio::select! {
                () = watchdog_token.cancelled() => break,
                () = sleep(interval) => {
                    let idle = watchdog_activity.elapsed();
                    if idle >= Duration::from_secs(idle_secs) {
                        debug!(phase = "idle_timeout", "UDP relay idle timeout");
                        watchdog_token.cancel();
                        break;
                    }
                }
            }
        }
    });
    let result = tokio::select! {
        result = up => result,
        result = down => result,
        () = token.cancelled() => Ok(()),
    };
    watchdog.abort();
    result
}

async fn udp_up<R>(
    reader: &mut R,
    session: &UdpSession,
    storage: &TrafficStorage,
    bucket: Option<&RateBucket>,
    token: &CancellationToken,
    activity: &Arc<Activity>,
) -> Result<()>
where
    R: AsyncRead + Unpin,
{
    // length comes from read_u16, so one max-sized buffer serves every packet.
    // Mirrors udp_down; allocating per packet cost ~150ns and added allocator jitter.
    let mut payload = vec![0u8; u16::MAX as usize];
    loop {
        let length = tokio::select! {
            () = token.cancelled() => return Ok(()),
            result = reader.read_u16() => result.map_err(|error| {
                udp_fail(
                    session.uid,
                    &session.target,
                    "up_read",
                    "read",
                    session.started,
                    &error,
                )
            })? as usize,
        };
        debug!(user = session.uid, target = %session.target, phase = "up_packet", length, "UDP packet received");
        tokio::select! {
            () = token.cancelled() => return Ok(()),
            result = reader.read_exact(&mut payload[..length]) => {
                result.map_err(|error| {
                    udp_fail(
                        session.uid,
                        &session.target,
                        "up_read_payload",
                        "read",
                        session.started,
                        &error,
                    )
                })?;
            }
        }
        activity.touch();
        if let Some(bucket) = bucket {
            bucket.acquire(length).await;
        }
        storage.up.fetch_add(length as u64, Ordering::Relaxed);
        tokio::select! {
            () = token.cancelled() => return Ok(()),
            result = session.socket.send(&payload[..length]) => {
                result.map_err(|error| {
                    udp_fail(
                        session.uid,
                        &session.target,
                        "up_send",
                        "send",
                        session.started,
                        &error,
                    )
                })?;
            }
        }
    }
}

async fn udp_down<W>(
    session: &UdpSession,
    writer: &mut W,
    storage: &TrafficStorage,
    bucket: Option<&RateBucket>,
    token: &CancellationToken,
    activity: &Arc<Activity>,
) -> Result<()>
where
    W: AsyncWrite + Unpin,
{
    let mut buffer = vec![0u8; 65537];
    loop {
        let read = tokio::select! {
            () = token.cancelled() => return Ok(()),
            result = session.socket.recv(&mut buffer[2..]) => {
                result.map_err(|error| {
                    udp_fail(
                        session.uid,
                        &session.target,
                        "down_recv",
                        "recv",
                        session.started,
                        &error,
                    )
                })?
            }
        };
        activity.touch();
        if let Some(bucket) = bucket {
            bucket.acquire(read).await;
        }
        debug!(user = session.uid, target = %session.target, phase = "down_packet", read, "UDP packet received");
        storage.down.fetch_add(read as u64, Ordering::Relaxed);
        buffer[..2].copy_from_slice(&(read as u16).to_be_bytes());
        let write = async {
            writer.write_all(&buffer[..2 + read]).await?;
            writer.flush().await
        };
        timeout(session.write_timeout, write)
            .await
            .map_err(|_| {
                udp_fail(
                    session.uid,
                    &session.target,
                    "down_write",
                    "timeout",
                    session.started,
                    &"UDP downstream write timeout",
                )
            })?
            .map_err(|error| {
                udp_fail(
                    session.uid,
                    &session.target,
                    "down_write",
                    "write",
                    session.started,
                    &error,
                )
            })?;
    }
}

struct PrefixedIo<T> {
    prefix: Vec<u8>,
    offset: usize,
    inner: T,
}

impl<T> PrefixedIo<T> {
    fn new(inner: T, prefix: Vec<u8>) -> Self {
        Self {
            prefix,
            offset: 0,
            inner,
        }
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for PrefixedIo<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        if self.offset < self.prefix.len() {
            let remaining = &self.prefix[self.offset..];
            let length = remaining.len().min(buffer.remaining());
            buffer.put_slice(&remaining[..length]);
            self.offset += length;
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buffer)
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for PrefixedIo<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buffer: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buffer)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;
    use crate::state::{NodeState, UserEntry};
    use base64::Engine;
    use tokio::net::{TcpListener, UdpSocket};

    fn context(uuid: Uuid) -> Arc<VlessContext> {
        let state = Arc::new(NodeState::new());
        state.users.apply(vec![(
            uuid,
            UserEntry {
                uid: 1,
                speed_limit: 0,
                device_limit: 0,
            },
        )]);
        let mut runtime = RuntimeConfig::default();
        runtime.allow_private_targets = true;
        Arc::new(VlessContext {
            state,
            runtime: Arc::new(runtime),
            node: Arc::new(NodeInfo::default()),
            encryption: None,
            cancel: CancellationToken::new(),
            dns: DnsCache::default(),
        })
    }

    fn ipv4_request(
        uuid: Uuid,
        command: u8,
        port: u16,
        target: std::net::Ipv4Addr,
        payload: &[u8],
    ) -> Vec<u8> {
        let mut data = Vec::new();
        data.push(0);
        data.extend_from_slice(uuid.as_bytes());
        data.push(0);
        data.push(command);
        data.extend_from_slice(&port.to_be_bytes());
        data.push(1);
        data.extend_from_slice(&target.octets());
        data.extend_from_slice(payload);
        data
    }

    #[test]
    fn private_targets_are_classified() {
        for blocked in [
            "127.0.0.1",
            "10.0.0.1",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.1.1",
            "100.64.0.1",
            "0.0.0.0",
            "::1",
            "fc00::1",
            "fe80::1",
            "::ffff:127.0.0.1",
        ] {
            assert!(!is_public_target(blocked.parse().unwrap()), "{blocked}");
        }
        for allowed in ["1.1.1.1", "8.8.8.8", "2606:4700:4700::1111"] {
            assert!(is_public_target(allowed.parse().unwrap()), "{allowed}");
        }
    }

    #[tokio::test]
    async fn handshake_times_out_without_header() {
        let uuid = Uuid::new_v4();
        let state = Arc::new(NodeState::new());
        state.users.apply(vec![(
            uuid,
            UserEntry {
                uid: 1,
                speed_limit: 0,
                device_limit: 0,
            },
        )]);
        let mut runtime = RuntimeConfig::default();
        runtime.vless_handshake_timeout_secs = 1;
        let context = Arc::new(VlessContext {
            state,
            runtime: Arc::new(runtime),
            node: Arc::new(NodeInfo::default()),
            encryption: None,
            cancel: CancellationToken::new(),
            dns: DnsCache::default(),
        });
        let (_client, server) = tokio::io::duplex(1024);
        let started = std::time::Instant::now();
        let error = serve(server, None, "203.0.113.7".parse().unwrap(), context)
            .await
            .unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(3));
        assert!(error.to_string().contains("handshake timeout"));
    }

    #[tokio::test]
    async fn private_target_is_rejected_by_default() {
        let uuid = Uuid::new_v4();
        let state = Arc::new(NodeState::new());
        state.users.apply(vec![(
            uuid,
            UserEntry {
                uid: 1,
                speed_limit: 0,
                device_limit: 0,
            },
        )]);
        let context = Arc::new(VlessContext {
            state,
            runtime: Arc::new(RuntimeConfig::default()),
            node: Arc::new(NodeInfo::default()),
            encryption: None,
            cancel: CancellationToken::new(),
            dns: DnsCache::default(),
        });
        let (mut client, server) = tokio::io::duplex(65536);
        let task = tokio::spawn(async move {
            serve(server, None, "203.0.113.7".parse().unwrap(), context).await
        });
        let request = ipv4_request(uuid, 1, 9, std::net::Ipv4Addr::LOCALHOST, b"");
        client.write_all(&request).await.unwrap();
        let error = task.await.unwrap().unwrap_err();
        assert!(error.to_string().contains("private"), "{error}");
    }

    #[tokio::test]
    async fn udp_payload_read_times_out() {
        let uuid = Uuid::new_v4();
        let state = Arc::new(NodeState::new());
        state.users.apply(vec![(
            uuid,
            UserEntry {
                uid: 1,
                speed_limit: 0,
                device_limit: 0,
            },
        )]);
        let mut runtime = RuntimeConfig::default();
        runtime.allow_private_targets = true;
        runtime.udp_idle_timeout_secs = 1;
        let context = Arc::new(VlessContext {
            state,
            runtime: Arc::new(runtime),
            node: Arc::new(NodeInfo::default()),
            encryption: None,
            cancel: CancellationToken::new(),
            dns: DnsCache::default(),
        });
        let (mut client, server) = tokio::io::duplex(65536);
        let task = tokio::spawn(async move {
            serve(server, None, "203.0.113.7".parse().unwrap(), context).await
        });
        let request = ipv4_request(uuid, 2, 9, std::net::Ipv4Addr::LOCALHOST, b"");
        client.write_all(&request).await.unwrap();
        client.write_all(&(5u16).to_be_bytes()).await.unwrap();
        let started = std::time::Instant::now();
        let result = timeout(Duration::from_secs(3), task).await;
        assert!(result.is_ok(), "udp payload read did not time out");
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[tokio::test]
    async fn malformed_vless_requests_do_not_hang_or_panic() {
        let uuid = Uuid::new_v4();
        let state = Arc::new(NodeState::new());
        state.users.apply(vec![(
            uuid,
            UserEntry {
                uid: 1,
                speed_limit: 0,
                device_limit: 0,
            },
        )]);
        let mut runtime = RuntimeConfig::default();
        runtime.allow_private_targets = true;
        runtime.vless_handshake_timeout_secs = 1;
        let context = Arc::new(VlessContext {
            state,
            runtime: Arc::new(runtime),
            node: Arc::new(NodeInfo::default()),
            encryption: None,
            cancel: CancellationToken::new(),
            dns: DnsCache::default(),
        });
        let mut cases: Vec<Vec<u8>> = Vec::new();
        cases.push(vec![1]); // bad version
        cases.push(vec![0, 1, 2]); // truncated uuid
        let mut bad_user = vec![0];
        bad_user.extend_from_slice(&[9u8; 16]);
        cases.push(bad_user); // unknown user
        let mut addons = vec![0];
        addons.extend_from_slice(uuid.as_bytes());
        addons.push(1); // addon length
        cases.push(addons);
        let mut bad_command = vec![0];
        bad_command.extend_from_slice(uuid.as_bytes());
        bad_command.extend_from_slice(&[0, 9]);
        cases.push(bad_command); // unsupported command
        let mut bad_address = vec![0];
        bad_address.extend_from_slice(uuid.as_bytes());
        bad_address.extend_from_slice(&[0, 1, 0, 80, 4]);
        cases.push(bad_address); // unsupported address type
        let mut empty_domain = vec![0];
        empty_domain.extend_from_slice(uuid.as_bytes());
        empty_domain.extend_from_slice(&[0, 1, 0, 80, 2, 0]);
        cases.push(empty_domain); // empty domain
        let mut truncated_domain = vec![0];
        truncated_domain.extend_from_slice(uuid.as_bytes());
        truncated_domain.extend_from_slice(&[0, 1, 0, 80, 2, 8]);
        truncated_domain.extend_from_slice(b"abc");
        cases.push(truncated_domain); // truncated domain
        for bytes in cases {
            let (mut client, server) = tokio::io::duplex(4096);
            let task = tokio::spawn({
                let context = context.clone();
                async move { serve(server, None, "203.0.113.7".parse().unwrap(), context).await }
            });
            client.write_all(&bytes).await.unwrap();
            let result = timeout(Duration::from_secs(2), task).await;
            assert!(result.is_ok(), "malformed request hung: {bytes:?}");
        }
    }

    #[tokio::test]
    async fn tcp_relay_echo() {
        let uuid = Uuid::new_v4();
        let echo = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = echo.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut stream, _) = echo.accept().await.unwrap();
            let mut buffer = [0u8; 4096];
            loop {
                let read = stream.read(&mut buffer).await.unwrap();
                if read == 0 {
                    break;
                }
                stream.write_all(&buffer[..read]).await.unwrap();
            }
        });

        let (client, server) = tokio::io::duplex(65536);
        let context = context(uuid);
        let task = tokio::spawn(async move {
            serve(server, None, "203.0.113.7".parse().unwrap(), context).await
        });
        let (mut client_reader, mut client_writer) = tokio::io::split(client);
        let request = ipv4_request(uuid, 1, port, std::net::Ipv4Addr::LOCALHOST, b"hello");
        client_writer.write_all(&request).await.unwrap();
        let mut response = [0u8; 2];
        client_reader.read_exact(&mut response).await.unwrap();
        assert_eq!(response, [0, 0]);
        let mut payload = [0u8; 5];
        client_reader.read_exact(&mut payload).await.unwrap();
        assert_eq!(&payload, b"hello");
        drop(client_writer);
        let _ = timeout(Duration::from_secs(2), task).await;
    }

    #[tokio::test]
    async fn tcp_half_close_drains_response() {
        let uuid = Uuid::new_v4();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buffer = [0u8; 1024];
            while stream.read(&mut buffer).await.unwrap() != 0 {}
            stream.write_all(b"bye").await.unwrap();
            stream.shutdown().await.unwrap();
        });
        let state = Arc::new(NodeState::new());
        state.users.apply(vec![(
            uuid,
            UserEntry {
                uid: 1,
                speed_limit: 0,
                device_limit: 0,
            },
        )]);
        let mut runtime = RuntimeConfig::default();
        runtime.allow_private_targets = true;
        runtime.drain_timeout_secs = 2;
        let context = Arc::new(VlessContext {
            state,
            runtime: Arc::new(runtime),
            node: Arc::new(NodeInfo::default()),
            encryption: None,
            cancel: CancellationToken::new(),
            dns: DnsCache::default(),
        });
        let (client, server) = tokio::io::duplex(65536);
        let task = tokio::spawn(async move {
            serve(server, None, "203.0.113.7".parse().unwrap(), context).await
        });
        let (mut reader, mut writer) = tokio::io::split(client);
        let request = ipv4_request(uuid, 1, port, std::net::Ipv4Addr::LOCALHOST, b"hello");
        writer.write_all(&request).await.unwrap();
        writer.shutdown().await.unwrap();
        let mut header = [0u8; 2];
        reader.read_exact(&mut header).await.unwrap();
        assert_eq!(header, [0, 0]);
        let mut response = [0u8; 3];
        timeout(Duration::from_secs(3), reader.read_exact(&mut response))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&response, b"bye");
        let _ = task.await;
    }

    #[tokio::test]
    async fn one_way_download_does_not_trip_idle_timeout() {
        let uuid = Uuid::new_v4();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            for _ in 0..20 {
                if stream.write_all(b"x").await.is_err() {
                    return;
                }
                sleep(Duration::from_millis(100)).await;
            }
            let _ = stream.shutdown().await;
        });
        let state = Arc::new(NodeState::new());
        state.users.apply(vec![(
            uuid,
            UserEntry {
                uid: 1,
                speed_limit: 0,
                device_limit: 0,
            },
        )]);
        let mut runtime = RuntimeConfig::default();
        runtime.allow_private_targets = true;
        runtime.connection_idle_timeout_secs = 1;
        runtime.drain_timeout_secs = 1;
        let context = Arc::new(VlessContext {
            state,
            runtime: Arc::new(runtime),
            node: Arc::new(NodeInfo::default()),
            encryption: None,
            cancel: CancellationToken::new(),
            dns: DnsCache::default(),
        });
        let (client, server) = tokio::io::duplex(65536);
        let task = tokio::spawn(async move {
            serve(server, None, "203.0.113.7".parse().unwrap(), context).await
        });
        let (mut reader, mut writer) = tokio::io::split(client);
        let request = ipv4_request(uuid, 1, port, std::net::Ipv4Addr::LOCALHOST, b"");
        writer.write_all(&request).await.unwrap();
        let mut header = [0u8; 2];
        reader.read_exact(&mut header).await.unwrap();
        assert_eq!(header, [0, 0]);
        let started = std::time::Instant::now();
        let mut received = 0;
        let result = timeout(Duration::from_secs(4), async {
            loop {
                let mut byte = [0u8; 1];
                reader.read_exact(&mut byte).await.unwrap();
                received += 1;
                if received == 20 {
                    break;
                }
            }
        })
        .await;
        assert!(result.is_ok(), "download was cut short at {received} bytes");
        assert_eq!(received, 20);
        assert!(started.elapsed() >= Duration::from_millis(1500));
        drop(writer);
        let _ = task.await;
    }

    #[tokio::test]
    async fn idle_timeout_zero_keeps_idle_connection() {
        let uuid = Uuid::new_v4();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            sleep(Duration::from_millis(1500)).await;
            let _ = stream.write_all(b"ok").await;
        });
        let state = Arc::new(NodeState::new());
        state.users.apply(vec![(
            uuid,
            UserEntry {
                uid: 1,
                speed_limit: 0,
                device_limit: 0,
            },
        )]);
        let mut runtime = RuntimeConfig::default();
        runtime.allow_private_targets = true;
        runtime.connection_idle_timeout_secs = 0;
        let context = Arc::new(VlessContext {
            state,
            runtime: Arc::new(runtime),
            node: Arc::new(NodeInfo::default()),
            encryption: None,
            cancel: CancellationToken::new(),
            dns: DnsCache::default(),
        });
        let (client, server) = tokio::io::duplex(65536);
        tokio::spawn(
            async move { serve(server, None, "203.0.113.7".parse().unwrap(), context).await },
        );
        let (mut reader, mut writer) = tokio::io::split(client);
        let request = ipv4_request(uuid, 1, port, std::net::Ipv4Addr::LOCALHOST, b"");
        writer.write_all(&request).await.unwrap();
        let mut header = [0u8; 2];
        reader.read_exact(&mut header).await.unwrap();
        assert_eq!(header, [0, 0]);
        let mut response = [0u8; 2];
        timeout(Duration::from_secs(4), reader.read_exact(&mut response))
            .await
            .expect("idle connection was closed with idle timeout disabled")
            .unwrap();
        assert_eq!(&response, b"ok");
        drop(writer);
    }

    #[tokio::test]
    async fn udp_one_way_download_does_not_trip_idle_timeout() {
        let uuid = Uuid::new_v4();
        let target = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let port = target.local_addr().unwrap().port();
        tokio::spawn(async move {
            let mut buffer = [0u8; 64];
            let (_, peer) = target.recv_from(&mut buffer).await.unwrap();
            for _ in 0..20 {
                if target.send_to(b"y", peer).await.is_err() {
                    return;
                }
                sleep(Duration::from_millis(100)).await;
            }
        });
        let state = Arc::new(NodeState::new());
        state.users.apply(vec![(
            uuid,
            UserEntry {
                uid: 1,
                speed_limit: 0,
                device_limit: 0,
            },
        )]);
        let mut runtime = RuntimeConfig::default();
        runtime.allow_private_targets = true;
        runtime.udp_idle_timeout_secs = 1;
        let context = Arc::new(VlessContext {
            state,
            runtime: Arc::new(runtime),
            node: Arc::new(NodeInfo::default()),
            encryption: None,
            cancel: CancellationToken::new(),
            dns: DnsCache::default(),
        });
        let (client, server) = tokio::io::duplex(65536);
        let task = tokio::spawn(async move {
            serve(server, None, "203.0.113.7".parse().unwrap(), context).await
        });
        let (mut reader, mut writer) = tokio::io::split(client);
        let request = ipv4_request(uuid, 2, port, std::net::Ipv4Addr::LOCALHOST, b"");
        writer.write_all(&request).await.unwrap();
        let mut header = [0u8; 2];
        reader.read_exact(&mut header).await.unwrap();
        assert_eq!(header, [0, 0]);
        writer.write_all(&(5u16).to_be_bytes()).await.unwrap();
        writer.write_all(b"start").await.unwrap();
        let started = std::time::Instant::now();
        let mut received = 0;
        let result = timeout(Duration::from_secs(4), async {
            loop {
                let mut length = [0u8; 2];
                reader.read_exact(&mut length).await.unwrap();
                let length = u16::from_be_bytes(length) as usize;
                let mut payload = vec![0u8; length];
                reader.read_exact(&mut payload).await.unwrap();
                received += 1;
                if received == 20 {
                    break;
                }
            }
        })
        .await;
        assert!(result.is_ok(), "udp download cut short at {received}");
        assert_eq!(received, 20);
        assert!(started.elapsed() >= Duration::from_millis(1500));
        drop(writer);
        let _ = task.await;
    }

    #[tokio::test]
    async fn encrypted_tcp_half_close_drains_response() {
        let uuid = Uuid::new_v4();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buffer = [0u8; 1024];
            while stream.read(&mut buffer).await.unwrap() != 0 {}
            stream.write_all(b"bye").await.unwrap();
            stream.shutdown().await.unwrap();
        });

        let server_secret = x25519_dalek::StaticSecret::random();
        let server_public = x25519_dalek::PublicKey::from(&server_secret);
        let private =
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(server_secret.to_bytes());
        let server =
            EncryptionServer::from_decryption(&format!("mlkem768x25519plus.native.0s.{private}"))
                .unwrap()
                .unwrap();
        let public =
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(server_public.to_bytes());
        let client_config = crate::encryption::ClientEncryptionConfig::parse(&format!(
            "mlkem768x25519plus.native.1rtt.{public}"
        ))
        .unwrap();

        let state = Arc::new(NodeState::new());
        state.users.apply(vec![(
            uuid,
            UserEntry {
                uid: 1,
                speed_limit: 0,
                device_limit: 0,
            },
        )]);
        let mut runtime = RuntimeConfig::default();
        runtime.allow_private_targets = true;
        runtime.drain_timeout_secs = 2;
        let context = Arc::new(VlessContext {
            state,
            runtime: Arc::new(runtime),
            node: Arc::new(NodeInfo::default()),
            encryption: Some(server),
            cancel: CancellationToken::new(),
            dns: DnsCache::default(),
        });

        let (client_net, server_net) = tokio::io::duplex(65536);
        let server_task = tokio::spawn({
            let context = context.clone();
            async move { serve(server_net, None, "203.0.113.7".parse().unwrap(), context).await }
        });
        let (client_app, client_pump) =
            crate::encryption::client_handshake(client_net, &client_config)
                .await
                .unwrap();
        let (mut reader, mut writer) = tokio::io::split(client_app);
        let request = ipv4_request(uuid, 1, port, std::net::Ipv4Addr::LOCALHOST, b"hello");
        writer.write_all(&request).await.unwrap();
        writer.shutdown().await.unwrap();
        let mut header = [0u8; 2];
        timeout(Duration::from_secs(5), reader.read_exact(&mut header))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(header, [0, 0]);
        let mut response = [0u8; 3];
        timeout(Duration::from_secs(5), reader.read_exact(&mut response))
            .await
            .expect("encrypted half-close response was truncated")
            .unwrap();
        assert_eq!(&response, b"bye");
        timeout(Duration::from_secs(5), server_task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        client_pump.abort();
    }

    #[tokio::test]
    async fn udp_relay_to_ipv6_target() {
        let uuid = Uuid::new_v4();
        let Ok(target) = UdpSocket::bind("[::1]:0").await else {
            return;
        };
        let port = target.local_addr().unwrap().port();
        tokio::spawn(async move {
            let mut buffer = [0u8; 64];
            let (read, peer) = target.recv_from(&mut buffer).await.unwrap();
            target.send_to(&buffer[..read], peer).await.unwrap();
        });
        let state = Arc::new(NodeState::new());
        state.users.apply(vec![(
            uuid,
            UserEntry {
                uid: 1,
                speed_limit: 0,
                device_limit: 0,
            },
        )]);
        let mut runtime = RuntimeConfig::default();
        runtime.allow_private_targets = true;
        let context = Arc::new(VlessContext {
            state,
            runtime: Arc::new(runtime),
            node: Arc::new(NodeInfo::default()),
            encryption: None,
            cancel: CancellationToken::new(),
            dns: DnsCache::default(),
        });
        let (client, server) = tokio::io::duplex(65536);
        tokio::spawn(
            async move { serve(server, None, "203.0.113.7".parse().unwrap(), context).await },
        );
        let (mut client_reader, mut client_writer) = tokio::io::split(client);
        let mut request = vec![0];
        request.extend_from_slice(uuid.as_bytes());
        request.extend_from_slice(&[0, 2]);
        request.extend_from_slice(&port.to_be_bytes());
        request.push(3);
        request.extend_from_slice(&std::net::Ipv6Addr::LOCALHOST.octets());
        client_writer.write_all(&request).await.unwrap();
        let mut header = [0u8; 2];
        client_reader.read_exact(&mut header).await.unwrap();
        assert_eq!(header, [0, 0]);
        client_writer
            .write_all(&(4u16).to_be_bytes())
            .await
            .unwrap();
        client_writer.write_all(b"ping").await.unwrap();
        let mut length = [0u8; 2];
        timeout(
            Duration::from_secs(3),
            client_reader.read_exact(&mut length),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(u16::from_be_bytes(length), 4);
        let mut payload = [0u8; 4];
        client_reader.read_exact(&mut payload).await.unwrap();
        assert_eq!(&payload, b"ping");
    }

    #[tokio::test]
    async fn udp_relay_echo() {
        let uuid = Uuid::new_v4();
        let echo = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let port = echo.local_addr().unwrap().port();
        tokio::spawn(async move {
            let mut buffer = [0u8; 4096];
            loop {
                let (read, peer) = echo.recv_from(&mut buffer).await.unwrap();
                echo.send_to(&buffer[..read], peer).await.unwrap();
            }
        });

        let (client, server) = tokio::io::duplex(65536);
        let context = context(uuid);
        tokio::spawn(
            async move { serve(server, None, "203.0.113.7".parse().unwrap(), context).await },
        );
        let (mut client_reader, mut client_writer) = tokio::io::split(client);
        let request = ipv4_request(uuid, 2, port, std::net::Ipv4Addr::LOCALHOST, b"");
        client_writer.write_all(&request).await.unwrap();
        let mut response = [0u8; 2];
        client_reader.read_exact(&mut response).await.unwrap();
        assert_eq!(response, [0, 0]);
        client_writer
            .write_all(&(4u16.to_be_bytes()))
            .await
            .unwrap();
        client_writer.write_all(b"ping").await.unwrap();
        let mut length = [0u8; 2];
        client_reader.read_exact(&mut length).await.unwrap();
        assert_eq!(u16::from_be_bytes(length), 4);
        let mut payload = [0u8; 4];
        client_reader.read_exact(&mut payload).await.unwrap();
        assert_eq!(&payload, b"ping");
    }

    #[tokio::test]
    async fn udp_relay_handles_max_and_varying_packet_sizes() {
        let uuid = Uuid::new_v4();
        let echo = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let port = echo.local_addr().unwrap().port();
        tokio::spawn(async move {
            let mut buffer = vec![0u8; u16::MAX as usize];
            loop {
                let (read, peer) = echo.recv_from(&mut buffer).await.unwrap();
                echo.send_to(&buffer[..read], peer).await.unwrap();
            }
        });

        let (client, server) = tokio::io::duplex(1 << 20);
        let context = context(uuid);
        tokio::spawn(
            async move { serve(server, None, "203.0.113.7".parse().unwrap(), context).await },
        );
        let (mut client_reader, mut client_writer) = tokio::io::split(client);
        let request = ipv4_request(uuid, 2, port, std::net::Ipv4Addr::LOCALHOST, b"");
        client_writer.write_all(&request).await.unwrap();
        let mut response = [0u8; 2];
        client_reader.read_exact(&mut response).await.unwrap();
        assert_eq!(response, [0, 0]);

        // 65507 is the real IPv4 UDP payload ceiling (65535 exceeds it and the
        // OS rejects the send). The short packet afterwards would expose stale
        // bytes if the reused buffer were sliced incorrectly.
        for size in [65507usize, 1, 1400, 65507] {
            let payload: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
            client_writer
                .write_all(&(size as u16).to_be_bytes())
                .await
                .unwrap();
            client_writer.write_all(&payload).await.unwrap();

            let mut length = [0u8; 2];
            client_reader.read_exact(&mut length).await.unwrap();
            assert_eq!(u16::from_be_bytes(length) as usize, size);
            let mut received = vec![0u8; size];
            client_reader.read_exact(&mut received).await.unwrap();
            assert_eq!(received, payload, "size {size}");
        }
    }

    #[tokio::test]
    async fn udp_setup_failure_does_not_send_success() {
        let uuid = Uuid::new_v4();
        let context = Arc::new(VlessContext {
            state: Arc::new(NodeState::new()),
            runtime: Arc::new(RuntimeConfig::default()),
            node: Arc::new(NodeInfo::default()),
            encryption: None,
            cancel: CancellationToken::new(),
            dns: DnsCache::default(),
        });
        context.state.users.apply(vec![(
            uuid,
            UserEntry {
                uid: 1,
                speed_limit: 0,
                device_limit: 0,
            },
        )]);
        let (mut client, server) = tokio::io::duplex(1024);
        let task = tokio::spawn(async move {
            serve(server, None, "203.0.113.7".parse().unwrap(), context).await
        });

        let request = ipv4_request(uuid, 2, 53, std::net::Ipv4Addr::LOCALHOST, b"");
        client.write_all(&request).await.unwrap();
        client.shutdown().await.unwrap();
        let mut response = Vec::new();
        client.read_to_end(&mut response).await.unwrap();
        assert!(response.is_empty(), "failure returned {response:?}");
        let error = task.await.unwrap().unwrap_err();
        assert!(error.to_string().contains("resolve"), "{error}");
    }

    #[tokio::test]
    async fn udp_zero_length_datagram_is_forwarded() {
        let uuid = Uuid::new_v4();
        let echo = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let port = echo.local_addr().unwrap().port();
        tokio::spawn(async move {
            let mut buffer = [0u8; 64];
            let (read, peer) = echo.recv_from(&mut buffer).await.unwrap();
            assert_eq!(read, 0);
            echo.send_to(&buffer[..read], peer).await.unwrap();
        });

        let (client, server) = tokio::io::duplex(1024);
        let context = context(uuid);
        let task = tokio::spawn(async move {
            serve(server, None, "203.0.113.7".parse().unwrap(), context).await
        });
        let (mut client_reader, mut client_writer) = tokio::io::split(client);
        let request = ipv4_request(uuid, 2, port, std::net::Ipv4Addr::LOCALHOST, b"");
        client_writer.write_all(&request).await.unwrap();
        let mut response = [0u8; 2];
        client_reader.read_exact(&mut response).await.unwrap();
        assert_eq!(response, [0, 0]);

        client_writer.write_all(&0u16.to_be_bytes()).await.unwrap();
        let mut length = [0u8; 2];
        timeout(
            Duration::from_secs(2),
            client_reader.read_exact(&mut length),
        )
        .await
        .expect("zero-length datagram was not returned")
        .unwrap();
        assert_eq!(length, [0, 0]);
        task.abort();
    }

    #[tokio::test]
    async fn udp_downstream_write_is_bounded_when_client_stops_reading() {
        let uuid = Uuid::new_v4();
        let target = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let port = target.local_addr().unwrap().port();
        tokio::spawn(async move {
            let mut buffer = [0u8; 64];
            let (_, peer) = target.recv_from(&mut buffer).await.unwrap();
            target.send_to(&[0u8; 64], peer).await.unwrap();
        });

        let mut runtime = RuntimeConfig::default();
        runtime.allow_private_targets = true;
        runtime.drain_timeout_secs = 1;
        let context = Arc::new(VlessContext {
            state: Arc::new(NodeState::new()),
            runtime: Arc::new(runtime),
            node: Arc::new(NodeInfo::default()),
            encryption: None,
            cancel: CancellationToken::new(),
            dns: DnsCache::default(),
        });
        context.state.users.apply(vec![(
            uuid,
            UserEntry {
                uid: 1,
                speed_limit: 0,
                device_limit: 0,
            },
        )]);
        let (client, server) = tokio::io::duplex(8);
        let task = tokio::spawn(async move {
            serve(server, None, "203.0.113.7".parse().unwrap(), context).await
        });
        let (mut client_reader, mut client_writer) = tokio::io::split(client);
        let request = ipv4_request(uuid, 2, port, std::net::Ipv4Addr::LOCALHOST, b"");
        client_writer.write_all(&request).await.unwrap();
        let mut response = [0u8; 2];
        client_reader.read_exact(&mut response).await.unwrap();
        assert_eq!(response, [0, 0]);
        client_writer.write_all(&1u16.to_be_bytes()).await.unwrap();
        client_writer.write_all(b"x").await.unwrap();

        let result = timeout(Duration::from_secs(3), task)
            .await
            .expect("UDP downstream write ignored the configured timeout");
        assert!(
            result.unwrap().is_err(),
            "stalled write should fail the session"
        );
    }

    #[tokio::test]
    async fn dns_cache_caches_positive_answers_and_expires() {
        let cache = DnsCache::with_capacity(8);
        let calls = Arc::new(AtomicU64::new(0));
        let addr: SocketAddr = "93.184.216.34:443".parse().unwrap();
        let lookup = |calls: Arc<AtomicU64>, addr: SocketAddr| {
            move || {
                let calls = calls.clone();
                async move {
                    calls.fetch_add(1, Ordering::Relaxed);
                    Ok::<_, std::io::Error>(vec![addr].into_iter())
                }
            }
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        let ttl = Some(Duration::from_millis(50));
        let first = resolve_domain_cached(
            &cache,
            ttl,
            "cache.test",
            443,
            false,
            deadline,
            lookup(calls.clone(), addr),
        )
        .await
        .unwrap();
        assert_eq!(first, vec![addr]);
        let second = resolve_domain_cached(
            &cache,
            ttl,
            "cache.test",
            443,
            false,
            deadline,
            lookup(calls.clone(), addr),
        )
        .await
        .unwrap();
        assert_eq!(second, vec![addr]);
        assert_eq!(
            calls.load(Ordering::Relaxed),
            1,
            "second lookup must hit the cache"
        );
        sleep(Duration::from_millis(80)).await;
        let _ = resolve_domain_cached(
            &cache,
            ttl,
            "cache.test",
            443,
            false,
            deadline,
            lookup(calls.clone(), addr),
        )
        .await
        .unwrap();
        assert_eq!(
            calls.load(Ordering::Relaxed),
            2,
            "expired entry must be re-resolved"
        );
    }

    #[tokio::test]
    async fn cancelled_dns_lookup_keeps_its_permit_until_lookup_finishes() {
        let semaphore = Arc::new(Semaphore::new(1));
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
        let first = tokio::spawn(run_bounded_lookup(semaphore.clone(), move || {
            let _ = started_tx.send(());
            let _ = release_rx.blocking_recv();
            Ok::<u8, std::io::Error>(1)
        }));
        started_rx.await.unwrap();
        first.abort();
        let _ = first.await;

        let second_semaphore = semaphore.clone();
        let (second_started_tx, second_started_rx) = tokio::sync::oneshot::channel();
        let mut second = tokio::spawn(async move {
            let _ = second_started_tx.send(());
            run_bounded_lookup(second_semaphore, || Ok::<u8, std::io::Error>(2)).await
        });
        // Only start measuring after the second task has actually been polled;
        // otherwise the 100 ms timeout could expire before it tries the permit.
        second_started_rx.await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(100), &mut second)
                .await
                .is_err(),
            "a cancelled lookup must keep its permit while getaddrinfo is running"
        );
        release_tx.send(()).unwrap();
        let result = tokio::time::timeout(Duration::from_secs(1), second)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(result, 2);
        assert_eq!(semaphore.available_permits(), 1);
    }

    #[tokio::test]
    async fn bounded_lookup_releases_its_permit_on_success_and_error() {
        let semaphore = Arc::new(Semaphore::new(1));
        let value = run_bounded_lookup(semaphore.clone(), || Ok::<u8, std::io::Error>(7))
            .await
            .unwrap();
        assert_eq!(value, 7);
        assert_eq!(semaphore.available_permits(), 1);

        let error = run_bounded_lookup(semaphore.clone(), || {
            Err::<u8, std::io::Error>(std::io::Error::other("lookup failed"))
        })
        .await
        .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::Other);
        assert_eq!(semaphore.available_permits(), 1);
    }

    #[tokio::test]
    async fn dns_cache_negative_entries_short_circuit_failures() {
        let cache = DnsCache::with_capacity(8);
        let calls = Arc::new(AtomicU64::new(0));
        let lookup = |calls: Arc<AtomicU64>| {
            move || {
                let calls = calls.clone();
                async move {
                    calls.fetch_add(1, Ordering::Relaxed);
                    Err::<std::vec::IntoIter<SocketAddr>, std::io::Error>(std::io::Error::other(
                        "resolver down",
                    ))
                }
            }
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        let ttl = Some(Duration::from_secs(30));
        assert!(
            resolve_domain_cached(
                &cache,
                ttl,
                "down.test",
                80,
                false,
                deadline,
                lookup(calls.clone())
            )
            .await
            .is_err()
        );
        assert!(
            resolve_domain_cached(
                &cache,
                ttl,
                "down.test",
                80,
                false,
                deadline,
                lookup(calls.clone())
            )
            .await
            .is_err()
        );
        assert_eq!(
            calls.load(Ordering::Relaxed),
            1,
            "negative entry must be cached"
        );
    }

    #[tokio::test]
    async fn dns_cache_rejects_and_caches_private_only_answers() {
        let cache = DnsCache::with_capacity(8);
        let calls = Arc::new(AtomicU64::new(0));
        let private: SocketAddr = "127.0.0.1:80".parse().unwrap();
        let lookup = |calls: Arc<AtomicU64>| {
            move || {
                let calls = calls.clone();
                async move {
                    calls.fetch_add(1, Ordering::Relaxed);
                    Ok::<_, std::io::Error>(vec![private].into_iter())
                }
            }
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        let ttl = Some(Duration::from_secs(30));
        assert!(
            resolve_domain_cached(
                &cache,
                ttl,
                "private.test",
                80,
                false,
                deadline,
                lookup(calls.clone())
            )
            .await
            .is_err()
        );
        assert!(
            resolve_domain_cached(
                &cache,
                ttl,
                "private.test",
                80,
                false,
                deadline,
                lookup(calls.clone())
            )
            .await
            .is_err()
        );
        assert_eq!(
            calls.load(Ordering::Relaxed),
            1,
            "private answers must not be re-resolved while cached"
        );
    }

    #[test]
    fn dns_cache_is_lru_bounded() {
        let cache = DnsCache::with_capacity(2);
        let now = Instant::now();
        let addr: SocketAddr = "93.184.216.34:443".parse().unwrap();
        let addrs = DnsEntryValue::Resolved(Arc::new(vec![addr]));
        cache.insert(
            ("a".to_owned(), 1),
            addrs.clone(),
            Duration::from_secs(30),
            now,
        );
        cache.insert(
            ("b".to_owned(), 2),
            addrs.clone(),
            Duration::from_secs(30),
            now,
        );
        assert!(cache.get(&("a".to_owned(), 1), now).is_some());
        cache.insert(("c".to_owned(), 3), addrs, Duration::from_secs(30), now);
        assert_eq!(cache.len(), 2);
        assert!(
            cache.get(&("b".to_owned(), 2), now).is_none(),
            "least recently used entry is evicted"
        );
        assert!(cache.get(&("a".to_owned(), 1), now).is_some());
        assert!(cache.get(&("c".to_owned(), 3), now).is_some());
    }

    #[test]
    fn dns_cache_invalidate_drops_entry() {
        let cache = DnsCache::with_capacity(2);
        let now = Instant::now();
        let addr: SocketAddr = "93.184.216.34:443".parse().unwrap();
        cache.insert(
            ("bad".to_owned(), 1),
            DnsEntryValue::Resolved(Arc::new(vec![addr])),
            Duration::from_secs(30),
            now,
        );
        assert_eq!(cache.len(), 1);
        cache.invalidate("bad", 1);
        assert_eq!(cache.len(), 0);
    }

    #[test]
    fn interleave_prefers_first_family_and_alternates() {
        let v6a: SocketAddr = "[2001:db8::1]:443".parse().unwrap();
        let v6b: SocketAddr = "[2001:db8::2]:443".parse().unwrap();
        let v4a: SocketAddr = "93.184.216.34:443".parse().unwrap();
        let v4b: SocketAddr = "93.184.216.35:443".parse().unwrap();
        assert_eq!(
            interleave_families(&[v6a, v6b, v4a, v4b]),
            vec![v6a, v4a, v6b, v4b]
        );
        assert_eq!(
            interleave_families(&[v4a, v6a, v4b, v6b]),
            vec![v4a, v6a, v4b, v6b]
        );
        assert_eq!(interleave_families(&[v4a]), vec![v4a]);
    }

    #[tokio::test]
    async fn connect_happy_fails_over_within_one_budget() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let live = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = listener.accept().await;
        });
        // Bind then immediately drop a port so the first candidate refuses quickly.
        let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let refused = closed.local_addr().unwrap();
        drop(closed);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        let stream = connect_happy(&[refused, live], deadline)
            .await
            .expect("must connect to the live address");
        assert_eq!(stream.peer_addr().unwrap(), live);
    }

    #[tokio::test]
    async fn negative_cache_messages_distinguish_lookup_failure_from_private_reject() {
        let cache = DnsCache::with_capacity(8);
        let calls = Arc::new(AtomicU64::new(0));
        let failing = |calls: Arc<AtomicU64>| {
            move || {
                let calls = calls.clone();
                async move {
                    calls.fetch_add(1, Ordering::Relaxed);
                    Err::<std::vec::IntoIter<SocketAddr>, std::io::Error>(std::io::Error::other(
                        "resolver down",
                    ))
                }
            }
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        let ttl = Some(Duration::from_secs(30));
        let first = resolve_domain_cached(
            &cache,
            ttl,
            "down.test",
            80,
            false,
            deadline,
            failing(calls.clone()),
        )
        .await
        .unwrap_err();
        assert!(
            format!("{first:#}").contains("DNS lookup failed"),
            "unexpected message: {first:#}"
        );
        let cached = resolve_domain_cached(
            &cache,
            ttl,
            "down.test",
            80,
            false,
            deadline,
            failing(calls.clone()),
        )
        .await
        .unwrap_err();
        let message = format!("{cached:#}");
        assert!(
            message.contains("failed recently"),
            "negative cache must not be reported as a private target: {message}"
        );
        assert!(!message.contains("private"), "{message}");

        let private: SocketAddr = "127.0.0.1:80".parse().unwrap();
        let private_lookup = |calls: Arc<AtomicU64>| {
            move || {
                let calls = calls.clone();
                async move {
                    calls.fetch_add(1, Ordering::Relaxed);
                    Ok::<_, std::io::Error>(vec![private].into_iter())
                }
            }
        };
        let private_error = resolve_domain_cached(
            &cache,
            ttl,
            "private.test",
            80,
            false,
            deadline,
            private_lookup(calls.clone()),
        )
        .await
        .unwrap_err();
        assert!(
            format!("{private_error:#}").contains("private or unavailable"),
            "{private_error:#}"
        );
    }

    #[tokio::test]
    async fn connect_failure_invalidates_cached_domain() {
        // Reserve then drop a port so the connection is refused quickly.
        let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = closed.local_addr().unwrap().port();
        drop(closed);
        let uuid = Uuid::new_v4();
        let context = context(uuid);
        let key = ("localhost".to_owned(), port);
        context.dns.insert(
            key.clone(),
            DnsEntryValue::Resolved(Arc::new(vec![SocketAddr::from(([127, 0, 0, 1], port))])),
            Duration::from_secs(30),
            Instant::now(),
        );
        assert_eq!(context.dns.len(), 1);
        let address = TargetAddress::Domain("localhost".to_owned());
        let error = open_target_connection(&address, port, context.as_ref())
            .await
            .expect_err("refused connection must fail");
        assert!(
            format!("{error:#}").contains("connect"),
            "unexpected error: {error:#}"
        );
        assert_eq!(
            context.dns.len(),
            0,
            "a failed connection must invalidate the cached address immediately"
        );
    }

    #[tokio::test]
    async fn successful_cached_connection_keeps_the_entry() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let _ = listener.accept().await;
        });
        let uuid = Uuid::new_v4();
        let context = context(uuid);
        let key = ("localhost".to_owned(), port);
        context.dns.insert(
            key.clone(),
            DnsEntryValue::Resolved(Arc::new(vec![SocketAddr::from(([127, 0, 0, 1], port))])),
            Duration::from_secs(30),
            Instant::now(),
        );
        let address = TargetAddress::Domain("localhost".to_owned());
        let stream = open_target_connection(&address, port, context.as_ref())
            .await
            .expect("cached address must connect");
        drop(stream);
        assert_eq!(context.dns.len(), 1, "successful connects keep the entry");
    }

    #[tokio::test]
    async fn truncated_vless_header_fails_without_hanging() {
        let uuid = Uuid::new_v4();
        let context = context(uuid);
        let (mut client, server) = tokio::io::duplex(64);
        client.write_all(&[0u8; 10]).await.unwrap();
        drop(client);
        let result = timeout(
            Duration::from_secs(2),
            serve(server, None, "203.0.113.7".parse().unwrap(), context),
        )
        .await
        .expect("truncated header must not hang");
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn vless_header_addons_are_rejected_in_one_read() {
        let uuid = Uuid::new_v4();
        let context = context(uuid);
        let (mut client, server) = tokio::io::duplex(128);
        let mut header = vec![0u8; 22];
        header[1..17].copy_from_slice(uuid.as_bytes());
        header[17] = 1; // addon length
        header[18] = 1; // command TCP
        header[19..21].copy_from_slice(&443u16.to_be_bytes());
        header[21] = 1; // address type IPv4
        client.write_all(&header).await.unwrap();
        let result = timeout(
            Duration::from_secs(2),
            serve(server, None, "203.0.113.7".parse().unwrap(), context),
        )
        .await
        .expect("must not hang")
        .expect_err("addons must be rejected");
        assert!(format!("{result}").contains("addons"));
    }
}
