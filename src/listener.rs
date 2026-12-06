use anyhow::{Context, Result, anyhow};
use arc_swap::ArcSwap;
use base64::Engine;
use bytes::BytesMut;
use futures::{SinkExt, StreamExt};
use parking_lot::Mutex;
use std::{
    net::{IpAddr, SocketAddr},
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    task::{Context as TaskContext, Poll},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf},
    net::{TcpSocket, TcpStream},
};
use tokio_tungstenite::{
    WebSocketStream, accept_hdr_async_with_config,
    tungstenite::{
        Message,
        handshake::server::{ErrorResponse, Request, Response},
        http::{HeaderMap, HeaderValue, StatusCode, header::HeaderName},
        protocol::WebSocketConfig,
    },
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use tracing::{debug, info, warn};

use v2node_rust::backoff::{AcceptBackoff, LogLimiter};

use crate::{
    capability::{
        CapabilityMetricsSnapshot, CapabilityMode, CapabilityRequest, CapabilityValidator,
        unix_time_now,
    },
    config::RuntimeConfig,
    limits::ConnectionLimiter,
    panel::NodeInfo,
    tls::TlsManager,
    vless::{self, VlessContext},
};

/// Explicit WebSocket-internal buffer size (read buffer and per-frame read
/// chunk). tungstenite's 128 KiB default dominates per-connection memory at
/// 4096 connections; 16 KiB keeps the relay buffer (32 KiB) as the main knob.
const WS_INTERNAL_BUFFER: usize = 16 * 1024;

/// Window-limited logs for the accept loop; a persistent error storm must not
/// serialize one file write per failed accept.
static ACCEPT_LOG: LogLimiter = LogLimiter::new(Duration::from_secs(5));
static LIMIT_LOG: LogLimiter = LogLimiter::new(Duration::from_secs(5));
static XFF_LOG: LogLimiter = LogLimiter::new(Duration::from_secs(5));

#[derive(Clone)]
pub struct ListenerConfig {
    pub bind: SocketAddr,
    pub path: String,
    pub host: Option<String>,
    pub trusted_xff: Vec<String>,
    pub early_data_max: usize,
    pub max_header_bytes: usize,
    pub max_message_bytes: usize,
    pub backlog: usize,
    pub connection_limit: Option<Arc<ConnectionLimiter>>,
    pub ws_handshake_timeout: Duration,
    pub tls_handshake_timeout: Duration,
    pub drain_timeout: Duration,
    pub heartbeat_interval: Duration,
    pub relay_buffer_size: usize,
    pub tcp_keepalive: Duration,
    pub tls: Option<tokio_rustls::TlsAcceptor>,
    /// Capability-token policy and replay-protection state.
    pub capability: CapabilityValidator,
}

impl ListenerConfig {
    pub fn from_node(
        node: &NodeInfo,
        runtime: &RuntimeConfig,
        tls: &TlsManager,
        connection_limit: Option<Arc<ConnectionLimiter>>,
    ) -> Result<Self> {
        let ip: IpAddr = node
            .listen_ip
            .parse()
            .with_context(|| format!("invalid listen_ip {:?}", node.listen_ip))?;
        let path = node
            .ws_path()
            .ok_or_else(|| anyhow!("network_settings.path is empty"))?
            .to_owned();
        let node_id = u32::try_from(node.id).unwrap_or_default();
        let capability_node_id = node
            .capability_settings()
            .and_then(|settings| settings.node_id)
            .unwrap_or(node_id);
        let capability =
            CapabilityValidator::from_settings(node.capability_settings(), capability_node_id)?;
        Ok(Self {
            bind: SocketAddr::new(ip, node.server_port),
            path,
            host: node.ws_host().map(ToOwned::to_owned),
            trusted_xff: node.trusted_x_forwarded_for.clone(),
            early_data_max: runtime.ws_early_data_max_bytes,
            max_header_bytes: runtime.ws_max_header_bytes,
            max_message_bytes: runtime.ws_max_message_bytes,
            backlog: runtime.listen_backlog,
            connection_limit,
            ws_handshake_timeout: Duration::from_secs(runtime.ws_handshake_timeout_secs),
            tls_handshake_timeout: Duration::from_secs(runtime.tls_handshake_timeout_secs),
            drain_timeout: Duration::from_secs(runtime.drain_timeout_secs.max(1)),
            heartbeat_interval: Duration::from_secs(runtime.ws_heartbeat_secs),
            relay_buffer_size: runtime.relay_buffer_size,
            tcp_keepalive: Duration::from_secs(runtime.tcp_keepalive_secs),
            tls: tls.acceptor(),
            capability,
        })
    }

    pub(crate) fn inherit_capability_state(&mut self, previous: &Self) {
        self.capability.inherit_state(&previous.capability);
    }
}

pub struct ListenerState {
    pub config: Arc<ListenerConfig>,
    pub context: Arc<VlessContext>,
}

pub struct NodeListener {
    #[allow(dead_code)]
    pub local_addr: SocketAddr,
    state: Arc<ArcSwap<ListenerState>>,
    join: tokio::task::JoinHandle<()>,
}

impl NodeListener {
    pub async fn start(
        config: Arc<ListenerConfig>,
        context: Arc<VlessContext>,
        cancel: CancellationToken,
        tracker: TaskTracker,
    ) -> Result<Self> {
        let socket = match config.bind {
            SocketAddr::V4(_) => TcpSocket::new_v4(),
            SocketAddr::V6(_) => TcpSocket::new_v6(),
        }
        .with_context(|| format!("create socket for {}", config.bind))?;
        #[cfg(unix)]
        socket
            .set_reuseaddr(true)
            .with_context(|| format!("set reuseaddr {}", config.bind))?;
        socket
            .bind(config.bind)
            .with_context(|| format!("bind {}", config.bind))?;
        let listener = socket
            .listen(u32::try_from(config.backlog).unwrap_or(u32::MAX))
            .with_context(|| format!("listen {}", config.bind))?;
        let local_addr = listener.local_addr().context("get listener address")?;
        info!(
            addr = %local_addr,
            path = %config.path,
            tls = config.tls.is_some(),
            "listener started"
        );
        let state = Arc::new(ArcSwap::from_pointee(ListenerState { config, context }));
        let accept_state = state.clone();
        let join = tokio::spawn(async move {
            let mut metrics_interval = tokio::time::interval(Duration::from_secs(60));
            metrics_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            metrics_interval.tick().await;
            let mut backoff = AcceptBackoff::new();
            loop {
                tokio::select! {
                    () = cancel.cancelled() => break,
                    _ = metrics_interval.tick() => {
                        let current = accept_state.load();
                        if current.config.capability.mode() != CapabilityMode::Off {
                            info!(
                                addr = %local_addr,
                                mode = ?current.config.capability.mode(),
                                metrics = ?current.config.capability.metrics_snapshot(),
                                "capability metrics"
                            );
                        }
                    }
                    accepted = listener.accept() => {
                        match accepted {
                            Ok((stream, peer)) => {
                                backoff.reset();
                                // Match the outbound side: Nagle would delay the 2-byte
                                // VLESS response and small TLS records by up to 40ms.
                                stream.set_nodelay(true).ok();
                                let current = accept_state.load();
                                let config = Arc::clone(&current.config);
                                if !config.tcp_keepalive.is_zero()
                                    && let Err(error) =
                                        v2node_rust::net::apply_tcp_keepalive(&stream, config.tcp_keepalive)
                                {
                                    // Per-socket interval/retries are unsupported on some
                                    // platforms; SO_KEEPALIVE is still on.
                                    debug!(peer = %peer, error = %error, "tcp keepalive partially applied");
                                }
                                let context = Arc::clone(&current.context);
                                let permit = match config.connection_limit.as_ref() {
                                    Some(limit) => match limit.try_acquire() {
                                        Some(permit) => Some(permit),
                                        None => {
                                            if let Some(suppressed) = LIMIT_LOG.allow() {
                                                warn!(
                                                    peer = %peer,
                                                    active = limit.active(),
                                                    max = limit.max(),
                                                    suppressed,
                                                    "connection limit reached; dropping connection"
                                                );
                                            }
                                            continue;
                                        }
                                    },
                                    None => None,
                                };
                                let connection_cancel = context.cancel.clone();
                                tracker.spawn(async move {
                                    let _permit = permit;
                                    tokio::select! {
                                        () = connection_cancel.cancelled() => {}
                                        result = handle_connection(stream, peer, config, context) => {
                                            if let Err(error) = result {
                                                debug!(peer = %peer, error = %error, "connection closed with error");
                                            }
                                        }
                                    }
                                });
                            }
                            Err(error) => {
                                // Accept errors are transient (EMFILE, ECONNABORTED, ...):
                                // back off like Go's net/http and never exit the loop.
                                if let Some(suppressed) = ACCEPT_LOG.allow() {
                                    warn!(
                                        error = %error,
                                        suppressed,
                                        "accept failed; retrying with backoff"
                                    );
                                }
                                tokio::time::sleep(backoff.next_delay()).await;
                            }
                        }
                    }
                }
            }
            let metrics = accept_state.load().config.capability.metrics_snapshot();
            info!(addr = %local_addr, ?metrics, "listener stopped");
        });
        Ok(Self {
            local_addr,
            state,
            join,
        })
    }

    pub fn update(&self, config: Arc<ListenerConfig>, context: Arc<VlessContext>) {
        let current = self.state.load_full();
        let mut config = (*config).clone();
        config.inherit_capability_state(&current.config);
        self.state.store(Arc::new(ListenerState {
            config: Arc::new(config),
            context,
        }));
        debug!(metrics = ?self.capability_metrics_snapshot(), "listener config updated");
    }

    /// Return the current capability counters without exposing request data or secrets.
    #[must_use]
    pub fn capability_metrics_snapshot(&self) -> CapabilityMetricsSnapshot {
        self.state.load().config.capability.metrics_snapshot()
    }

    pub async fn wait(self) {
        let _ = self.join.await;
    }
}

async fn handle_connection(
    stream: TcpStream,
    peer: SocketAddr,
    config: Arc<ListenerConfig>,
    context: Arc<VlessContext>,
) -> Result<()> {
    let peer_ip = peer.ip();
    if let Some(acceptor) = config.tls.as_ref() {
        let stream = tokio::time::timeout(config.tls_handshake_timeout, acceptor.accept(stream))
            .await
            .map_err(|_| anyhow!("TLS handshake timeout"))?
            .context("TLS handshake failed")?;
        run_ws(stream, peer_ip, config, context).await
    } else {
        run_ws(stream, peer_ip, config, context).await
    }
}

async fn run_ws<S>(
    stream: S,
    peer_ip: IpAddr,
    config: Arc<ListenerConfig>,
    context: Arc<VlessContext>,
) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (ws, early, client_ip) = ws_handshake(stream, peer_ip, config.clone()).await?;
    let (io, pump) = ws_to_io(
        ws,
        config.relay_buffer_size,
        config.heartbeat_interval,
        config.drain_timeout,
    );
    let result = vless::serve(io, early, client_ip, context).await;
    let mut pump = pump;
    // A failed pre-auth handshake has no business tail to drain: give the pump
    // a short Close window, then cancel it so unauthenticated connections do
    // not hold a global permit for `drain_timeout` seconds. Successful
    // connections keep the WS half-close drain semantics below.
    if result.is_err() {
        let _ = tokio::time::timeout(Duration::from_millis(250), &mut pump).await;
        pump.abort();
        return result;
    }
    // The pump task already bounds its own half-close drain; this outer wait is
    // a final guard against a stuck dialect peer.
    let pump_deadline = config.drain_timeout + Duration::from_secs(1);
    if tokio::time::timeout(pump_deadline, &mut pump)
        .await
        .is_err()
    {
        pump.abort();
    }
    result
}

#[derive(Default)]
struct HandshakeCapture {
    early_data: Option<Vec<u8>>,
    client_ip: Option<IpAddr>,
}

struct HeaderLimitState {
    read: AtomicUsize,
    done: AtomicBool,
    limit: usize,
}

struct HeaderLimitedStream<S> {
    inner: S,
    state: Arc<HeaderLimitState>,
}

impl<S: AsyncRead + Unpin> AsyncRead for HeaderLimitedStream<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let this = self.get_mut();
        let before = buffer.filled().len();
        match Pin::new(&mut this.inner).poll_read(cx, buffer) {
            Poll::Ready(Ok(())) => {
                let added = buffer.filled().len() - before;
                if added > 0 && !this.state.done.load(Ordering::Relaxed) {
                    let total = this.state.read.fetch_add(added, Ordering::Relaxed) + added;
                    if total > this.state.limit {
                        return Poll::Ready(Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            "websocket header size limit exceeded",
                        )));
                    }
                }
                Poll::Ready(Ok(()))
            }
            other => other,
        }
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for HeaderLimitedStream<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buffer: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write(cx, buffer)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

#[allow(clippy::result_large_err)]
async fn ws_handshake<S>(
    stream: S,
    peer_ip: IpAddr,
    config: Arc<ListenerConfig>,
) -> Result<(
    WebSocketStream<HeaderLimitedStream<S>>,
    Option<Vec<u8>>,
    IpAddr,
)>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let capture = Arc::new(Mutex::new(HandshakeCapture::default()));
    let capture_callback = capture.clone();
    let config_callback = config.clone();
    let limit_state = Arc::new(HeaderLimitState {
        read: AtomicUsize::new(0),
        done: AtomicBool::new(false),
        limit: config.max_header_bytes,
    });
    let limit_callback = limit_state.clone();
    let callback = move |request: &Request,
                         mut response: Response|
          -> Result<Response, ErrorResponse> {
        if limit_callback.read.load(Ordering::Relaxed) > limit_callback.limit {
            return Err(error_response(
                StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE,
                "request headers too large",
            ));
        }
        if request.uri().path() != config_callback.path {
            return Err(error_response(StatusCode::NOT_FOUND, "not found"));
        }
        if let Some(expected_host) = config_callback.host.as_deref() {
            let request_host = request
                .headers()
                .get("host")
                .and_then(|value| value.to_str().ok())
                .unwrap_or("");
            if !is_valid_http_host(request_host, expected_host) {
                return Err(error_response(StatusCode::NOT_FOUND, "not found"));
            }
        }
        let capability_mode = config_callback.capability.mode();
        if capability_mode != CapabilityMode::Off {
            if capability_mode == CapabilityMode::Required
                && request.headers().contains_key("sec-websocket-protocol")
            {
                return Err(error_response(StatusCode::NOT_FOUND, "not found"));
            }
            if request.headers().get_all("host").iter().count() != 1
                || request
                    .headers()
                    .get_all("sec-websocket-key")
                    .iter()
                    .count()
                    != 1
            {
                return Err(error_response(StatusCode::NOT_FOUND, "not found"));
            }
            let capability_values: Vec<&[u8]> = request
                .headers()
                .get_all(config_callback.capability.header_name())
                .iter()
                .map(|value| value.as_bytes())
                .collect();
            let capability_request = CapabilityRequest {
                host: request
                    .headers()
                    .get("host")
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or(""),
                raw_request_target: if request.uri().scheme().is_none()
                    && request.uri().authority().is_none()
                {
                    request
                        .uri()
                        .path_and_query()
                        .map(|value| value.as_str())
                        .unwrap_or_else(|| request.uri().path())
                } else {
                    ""
                },
                sec_websocket_key: request
                    .headers()
                    .get("sec-websocket-key")
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or(""),
                has_early_data: request.headers().contains_key("sec-websocket-protocol"),
            };
            if let Err(reason) = config_callback.capability.validate(
                &capability_values,
                &capability_request,
                unix_time_now(),
                config_callback.max_header_bytes,
            ) {
                debug!(reason = reason.as_str(), "capability token rejected");
                return Err(error_response(StatusCode::NOT_FOUND, "not found"));
            }
        }
        let early_header = request
            .headers()
            .get("sec-websocket-protocol")
            .and_then(|value| value.to_str().ok());
        let early_data = early_header.and_then(|raw| {
            match decode_early_data(raw, config_callback.early_data_max) {
                Ok(data) => data,
                Err(error) => {
                    warn!(error = %error, "ignore invalid websocket early data");
                    None
                }
            }
        });
        if early_data.is_some()
            && let Some(raw) = early_header
        {
            let header_value = HeaderValue::from_str(raw)
                .map_err(|_| error_response(StatusCode::BAD_REQUEST, "bad websocket protocol"))?;
            response.headers_mut().insert(
                HeaderName::from_static("sec-websocket-protocol"),
                header_value,
            );
        }
        let client_ip = apply_trusted_xff(request.headers(), &config_callback.trusted_xff, peer_ip);
        let mut captured = capture_callback.lock();
        captured.early_data = early_data;
        captured.client_ip = Some(client_ip);
        limit_callback.done.store(true, Ordering::Relaxed);
        Ok(response)
    };
    let mut ws_config = WebSocketConfig::default();
    // Explicit WS-internal buffers; the tungstenite 128 KiB defaults dominate
    // per-connection memory at the global 4096 connection cap.
    ws_config.read_buffer_size = WS_INTERNAL_BUFFER;
    ws_config.write_buffer_size = WS_INTERNAL_BUFFER;
    ws_config.max_message_size = Some(config.max_message_bytes);
    ws_config.max_frame_size = Some(config.max_message_bytes);
    let limited = HeaderLimitedStream {
        inner: stream,
        state: limit_state,
    };
    let ws = tokio::time::timeout(
        config.ws_handshake_timeout,
        accept_hdr_async_with_config(limited, callback, Some(ws_config)),
    )
    .await
    .map_err(|_| anyhow!("websocket handshake timeout"))?
    .map_err(|error| anyhow!("websocket handshake failed: {error}"))?;
    let mut captured = capture.lock();
    let early = captured.early_data.take();
    let client_ip = captured.client_ip.unwrap_or(peer_ip);
    Ok((ws, early, client_ip))
}

async fn heartbeat_tick(timer: &mut Option<tokio::time::Interval>) {
    match timer {
        Some(timer) => {
            timer.tick().await;
        }
        None => std::future::pending::<()>().await,
    }
}

fn ws_to_io<S>(
    ws: WebSocketStream<S>,
    buffer_size: usize,
    heartbeat: Duration,
    drain: Duration,
) -> (tokio::io::DuplexStream, tokio::task::JoinHandle<()>)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let capacity = buffer_size.max(1024);
    let frame_size = WS_INTERNAL_BUFFER.min(capacity);
    let (app, pump_io) = tokio::io::duplex(capacity);
    let join = tokio::spawn(async move {
        let (mut app_reader, mut app_writer) = tokio::io::split(pump_io);
        let (mut ws_sink, mut ws_stream) = ws.split();
        let (control_tx, mut control_rx) = tokio::sync::mpsc::channel(32);
        let last_activity = Arc::new(Mutex::new(Instant::now()));
        let inbound_activity = last_activity.clone();
        let inbound = async move {
            loop {
                let message = ws_stream.next().await;
                if message.is_some() {
                    *inbound_activity.lock() = Instant::now();
                }
                match message {
                    Some(Ok(Message::Binary(data))) => {
                        if app_writer.write_all(&data).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Text(text))) => {
                        if app_writer
                            .write_all(text.as_str().as_bytes())
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                    Some(Ok(Message::Ping(data))) => {
                        let _ = control_tx.try_send(Message::Pong(data));
                    }
                    Some(Ok(Message::Close(_))) => {
                        // Client Close: reply and stop the outbound loop now
                        // instead of waiting for app EOF / the drain timeout
                        // (m4). tungstenite allows sending Close after receiving.
                        let _ = control_tx.try_send(Message::Close(None));
                        break;
                    }
                    None | Some(Err(_)) => break,
                    Some(Ok(_)) => {}
                }
            }
            let _ = app_writer.shutdown().await;
        };
        let outbound_activity = last_activity.clone();
        let outbound = async move {
            let mut buffer = BytesMut::with_capacity(frame_size);
            let mut heartbeat_timer = (!heartbeat.is_zero()).then(|| {
                tokio::time::interval_at(tokio::time::Instant::now() + heartbeat, heartbeat)
            });
            loop {
                tokio::select! {
                    read = app_reader.read_buf(&mut buffer) => {
                        match read {
                            Ok(0) => {
                                // Origin FIN: send Close but keep reading until the
                                // peer confirms; inbound keeps draining the tail.
                                let _ = ws_sink.send(Message::Close(None)).await;
                                break;
                            }
                            Ok(read) => {
                                // O(1) hand-off: the frame owns the filled prefix;
                                // no per-frame `to_vec` memcpy.
                                let chunk = buffer.split_to(read).freeze();
                                buffer.reserve(frame_size);
                                if ws_sink.send(Message::Binary(chunk)).await.is_err() {
                                    break;
                                }
                                *outbound_activity.lock() = Instant::now();
                            }
                            Err(_) => break,
                        }
                    }
                    control = control_rx.recv() => {
                        match control {
                            Some(message) => {
                                let closing = matches!(&message, Message::Close(_));
                                if ws_sink.send(message).await.is_err() {
                                    break;
                                }
                                if closing {
                                    // Close handshake initiated; converge
                                    // immediately (m4).
                                    break;
                                }
                            }
                            None => break,
                        }
                    }
                    () = heartbeat_tick(&mut heartbeat_timer) => {
                        let idle = outbound_activity.lock().elapsed();
                        if idle >= heartbeat.saturating_mul(3) {
                            let _ = tokio::time::timeout(
                                Duration::from_secs(1),
                                ws_sink.send(Message::Close(None)),
                            )
                            .await;
                            break;
                        }
                        if ws_sink.send(Message::Ping(Vec::new().into())).await.is_err() {
                            break;
                        }
                    }
                }
            }
            let _ = ws_sink.close().await;
        };
        tokio::pin!(inbound);
        tokio::pin!(outbound);
        // Half-close drain state machine (P2-9): the first direction to finish
        // must not discard the other. Client Close/EOF shuts the app write side
        // and waits for in-flight downstream data; origin EOF sends a Close and
        // keeps reading the client's tail until it confirms. The second phase is
        // bounded by `drain`.
        let inbound_first = tokio::select! {
            () = &mut inbound => true,
            () = &mut outbound => false,
        };
        let _ = if inbound_first {
            tokio::time::timeout(drain, &mut outbound).await
        } else {
            tokio::time::timeout(drain, &mut inbound).await
        };
    });
    (app, join)
}

fn error_response(status: StatusCode, message: &str) -> ErrorResponse {
    let mut response =
        tokio_tungstenite::tungstenite::http::Response::new(Some(message.to_owned()));
    *response.status_mut() = status;
    response
}

fn is_valid_http_host(request: &str, config: &str) -> bool {
    if request.contains(':') {
        match request.rsplit_once(':') {
            Some((host, _)) => host.eq_ignore_ascii_case(config),
            None => false,
        }
    } else {
        request.eq_ignore_ascii_case(config)
    }
}

fn apply_trusted_xff(headers: &HeaderMap, trusted: &[String], peer_ip: IpAddr) -> IpAddr {
    for name in trusted {
        let Some(value) = headers
            .get(name.as_str())
            .and_then(|value| value.to_str().ok())
        else {
            continue;
        };
        let first = value.split(',').next().unwrap_or("").trim();
        return first.parse::<IpAddr>().unwrap_or(peer_ip);
    }
    warn_untrusted_xff(headers, trusted, &XFF_LOG);
    peer_ip
}

/// Emit at most one X-Forwarded-For warning per limiter window. The header is
/// client-controlled, so an unthrottled warning turns every handshake into a
/// synchronous log write.
fn warn_untrusted_xff(headers: &HeaderMap, trusted: &[String], limiter: &LogLimiter) {
    if !headers.contains_key("x-forwarded-for") {
        return;
    }
    let Some(suppressed) = limiter.allow() else {
        return;
    };
    if trusted.is_empty() {
        warn!(
            suppressed,
            "received X-Forwarded-For but trusted_x_forwarded_for is not configured; ignoring"
        );
    } else {
        warn!(suppressed, "ignored potentially forged X-Forwarded-For");
    }
}

fn decode_early_data(raw: &str, max: usize) -> Result<Option<Vec<u8>>> {
    let normalized = raw.replace('+', "-").replace('/', "_");
    let trimmed = normalized.trim_end_matches('=');
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(trimmed)
        .context("decode websocket early data")?;
    if bytes.len() > max {
        return Err(anyhow!(
            "websocket early data {} exceeds limit {}",
            bytes.len(),
            max
        ));
    }
    Ok(if bytes.is_empty() { None } else { Some(bytes) })
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;
    use crate::capability::{
        CapabilityMode, CapabilitySettings, mint_capability_token, unix_time_now,
    };
    use crate::config::RuntimeConfig;
    use crate::panel::NodeInfo;
    use crate::state::{NodeState, UserEntry};
    use crate::tls::TlsManager;
    use crate::vless::VlessContext;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::{
        Error,
        client::IntoClientRequest,
        http::{HeaderValue, Request, StatusCode},
    };
    use uuid::Uuid;

    fn runtime() -> RuntimeConfig {
        let mut runtime = RuntimeConfig::default();
        runtime.allow_private_targets = true;
        runtime
    }

    fn node_fixture() -> NodeInfo {
        serde_json::from_value(serde_json::json!({
            "listen_ip": "127.0.0.1",
            "server_port": 0,
            "network": "ws",
            "network_settings": {
                "path": "/cdn-api",
                "headers": {"Host": "example.com"}
            },
            "protocol": "vless",
            "tls": 1,
            "tls_settings": {
                "server_name": "example.com",
                "cert_mode": "none"
            },
            "flow": "",
            "encryption": "",
            "trusted_x_forwarded_for": ["X-Forwarded-For"],
            "base_config": {},
            "routes": []
        }))
        .unwrap()
    }

    fn vless_context(uuid: Uuid) -> Arc<VlessContext> {
        let state = Arc::new(NodeState::new());
        state.users.apply(vec![(
            uuid,
            UserEntry {
                uid: 1,
                speed_limit: 0,
                device_limit: 0,
            },
        )]);
        Arc::new(VlessContext {
            state,
            runtime: Arc::new(runtime()),
            node: Arc::new(node_fixture()),
            encryption: None,
            cancel: CancellationToken::new(),
            dns: Default::default(),
        })
    }

    fn ipv4_request(uuid: Uuid, command: u8, port: u16, payload: &[u8]) -> Vec<u8> {
        let mut data = Vec::new();
        data.push(0);
        data.extend_from_slice(uuid.as_bytes());
        data.push(0);
        data.push(command);
        data.extend_from_slice(&port.to_be_bytes());
        data.push(1);
        data.extend_from_slice(&[127, 0, 0, 1]);
        data.extend_from_slice(payload);
        data
    }

    const CAPABILITY_SECRET: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8";

    fn capability_secret() -> [u8; 32] {
        base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(CAPABILITY_SECRET)
            .unwrap()
            .try_into()
            .unwrap()
    }

    fn capability_node(mode: CapabilityMode) -> NodeInfo {
        let mut node = node_fixture();
        node.id = 10;
        node.network_settings.as_mut().unwrap().capability = Some(CapabilitySettings {
            mode,
            header: "X-Wxmuma-Capability".to_owned(),
            max_ttl_sec: 300,
            clock_skew_sec: 120,
            node_id: None,
            current: Some(crate::capability::CapabilityKey {
                kid: "current".to_owned(),
                secret: CAPABILITY_SECRET.to_owned(),
            }),
            previous: None,
        });
        node
    }

    fn capability_request(port: u16, path: &str, host: &str) -> Request<()> {
        let mut request = format!("ws://127.0.0.1:{port}{path}")
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert("Host", HeaderValue::from_str(host).unwrap());
        request
    }

    fn sign_capability_request(
        request: &Request<()>,
        kid: &str,
        node_id: u32,
        iat: i64,
        exp: i64,
    ) -> String {
        let key = request
            .headers()
            .get("sec-websocket-key")
            .and_then(|value| value.to_str().ok())
            .unwrap();
        let host = request
            .headers()
            .get("host")
            .and_then(|value| value.to_str().ok())
            .unwrap();
        let target = request
            .uri()
            .path_and_query()
            .map(|value| value.as_str())
            .unwrap();
        mint_capability_token(
            &capability_secret(),
            kid,
            node_id,
            host,
            target,
            key,
            iat,
            exp,
            rand::random(),
        )
        .unwrap()
    }

    async fn websocket_status(request: Request<()>) -> StatusCode {
        let uri = request.uri().clone();
        match tokio_tungstenite::connect_async(request).await {
            Ok((_, response)) => response.status(),
            Err(Error::Http(response)) => response.status(),
            Err(error) => panic!("unexpected WebSocket error for {uri}: {error}"),
        }
    }

    async fn capability_status(mut request: Request<()>, token: &str) -> StatusCode {
        request
            .headers_mut()
            .insert("X-Wxmuma-Capability", HeaderValue::from_str(token).unwrap());
        websocket_status(request).await
    }

    async fn start_capability_listener(
        node: NodeInfo,
        nonce_capacity: Option<usize>,
    ) -> (NodeListener, CancellationToken) {
        let manager = TlsManager::new();
        manager.apply_node(&node, &runtime()).unwrap();
        let mut config = ListenerConfig::from_node(&node, &runtime(), &manager, None).unwrap();
        if let Some(capacity) = nonce_capacity {
            config.capability = config.capability.with_nonce_capacity(capacity).unwrap();
        }
        let cancel = CancellationToken::new();
        let listener = NodeListener::start(
            Arc::new(config),
            vless_context(Uuid::new_v4()),
            cancel.clone(),
            TaskTracker::new(),
        )
        .await
        .unwrap();
        (listener, cancel)
    }

    #[test]
    fn host_validation_matches_xray() {
        assert!(is_valid_http_host("example.com", "example.com"));
        assert!(is_valid_http_host("EXAMPLE.COM", "example.com"));
        assert!(is_valid_http_host("example.com:443", "example.com"));
        assert!(!is_valid_http_host("evil.example.com", "example.com"));
        assert!(!is_valid_http_host("evil.example.com:443", "example.com"));
    }

    #[test]
    fn xff_uses_first_ip_only_when_trusted_header_present() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-forwarded-for",
            HeaderValue::from_static("203.0.113.7, 10.0.0.1"),
        );
        let trusted = vec!["X-Forwarded-For".to_owned()];
        assert_eq!(
            apply_trusted_xff(&headers, &trusted, "127.0.0.1".parse().unwrap()),
            "203.0.113.7".parse::<IpAddr>().unwrap()
        );
        assert_eq!(
            apply_trusted_xff(&headers, &[], "127.0.0.1".parse().unwrap()),
            "127.0.0.1".parse::<IpAddr>().unwrap()
        );
    }

    #[test]
    fn xff_uses_the_trusted_header_value() {
        let mut headers = HeaderMap::new();
        headers.insert("x-real-ip", HeaderValue::from_static("198.51.100.9"));
        let trusted = vec!["X-Real-IP".to_owned()];
        assert_eq!(
            apply_trusted_xff(&headers, &trusted, "127.0.0.1".parse().unwrap()),
            "198.51.100.9".parse::<IpAddr>().unwrap()
        );
    }

    #[test]
    fn xff_warning_is_rate_limited_but_first_line_is_kept() {
        use std::sync::{Arc as StdArc, Mutex as StdMutex};
        use tracing::field::{Field, Visit};
        use tracing::{Event, Subscriber};
        use tracing_subscriber::layer::{Context as LayerContext, Layer, SubscriberExt};

        #[derive(Default)]
        struct Captured {
            lines: StdMutex<Vec<(String, Option<u64>)>>,
        }

        struct Capture(StdArc<Captured>);

        #[derive(Default)]
        struct Fields {
            message: String,
            suppressed: Option<u64>,
        }

        impl Visit for Fields {
            fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
                if field.name() == "message" {
                    self.message = format!("{value:?}");
                }
            }

            fn record_u64(&mut self, field: &Field, value: u64) {
                if field.name() == "suppressed" {
                    self.suppressed = Some(value);
                }
            }
        }

        impl<S: Subscriber> Layer<S> for Capture {
            fn on_event(&self, event: &Event<'_>, _context: LayerContext<'_, S>) {
                let mut fields = Fields::default();
                event.record(&mut fields);
                self.0
                    .lines
                    .lock()
                    .unwrap()
                    .push((fields.message, fields.suppressed));
            }
        }

        let captured = StdArc::new(Captured::default());
        let subscriber = tracing_subscriber::registry().with(Capture(captured.clone()));
        // A 200 ms window leaves ample margin against scheduler jitter on a
        // shared Windows host while still keeping the test fast.
        let limiter = LogLimiter::new(Duration::from_millis(200));
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", HeaderValue::from_static("203.0.113.7"));
        tracing::subscriber::with_default(subscriber, || {
            warn_untrusted_xff(&headers, &[], &limiter);
            warn_untrusted_xff(&headers, &[], &limiter);
            warn_untrusted_xff(&headers, &["X-Forwarded-For".to_owned()], &limiter);
            assert_eq!(
                captured.lines.lock().unwrap().len(),
                1,
                "only the first warning in the window may be emitted"
            );
            std::thread::sleep(Duration::from_millis(450));
            warn_untrusted_xff(&headers, &[], &limiter);
            let lines = captured.lines.lock().unwrap();
            assert_eq!(lines.len(), 2);
            assert_eq!(lines[0].1, Some(0), "the first line must not be dropped");
            assert_eq!(
                lines[1].1,
                Some(2),
                "both suppressed lines must be counted in the next window"
            );
        });
    }

    #[tokio::test]
    async fn invalid_vless_header_releases_the_connection_before_drain_timeout() {
        let uuid = Uuid::new_v4();
        let manager = TlsManager::new();
        let node = node_fixture();
        manager.apply_node(&node, &runtime()).unwrap();
        let mut config = ListenerConfig::from_node(&node, &runtime(), &manager, None).unwrap();
        let limit = Arc::new(ConnectionLimiter::new(8));
        config.connection_limit = Some(limit.clone());
        let cancel = CancellationToken::new();
        let listener = NodeListener::start(
            Arc::new(config),
            vless_context(uuid),
            cancel.clone(),
            TaskTracker::new(),
        )
        .await
        .unwrap();
        let addr = listener.local_addr;

        let mut stream = TcpStream::connect(addr).await.unwrap();
        let key = base64::engine::general_purpose::STANDARD.encode([7u8; 16]);
        let request = format!(
            "GET /cdn-api HTTP/1.1\r\nHost: example.com\r\nUpgrade: websocket\r\n\
             Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        let mut buffer = [0u8; 1024];
        loop {
            let read = stream.read(&mut buffer).await.unwrap();
            assert!(read > 0, "server closed before the WS upgrade");
            response.extend_from_slice(&buffer[..read]);
            if response.windows(4).any(|window| window == b"\r\n\r\n") {
                break;
            }
        }
        assert!(
            String::from_utf8_lossy(&response).starts_with("HTTP/1.1 101"),
            "unexpected handshake response: {}",
            String::from_utf8_lossy(&response)
        );

        // Masked binary frame with an invalid VLESS version byte. The client
        // never sends a WS Close afterwards, so only the error-path abort can
        // release the connection before `DrainTimeoutSecs`.
        let payload = [1u8; 22];
        let mask = [0x11u8, 0x22, 0x33, 0x44];
        let mut frame = vec![0x82, 0x80 | payload.len() as u8];
        frame.extend_from_slice(&mask);
        for (index, byte) in payload.iter().enumerate() {
            frame.push(byte ^ mask[index % mask.len()]);
        }
        stream.write_all(&frame).await.unwrap();

        let closed = tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                match stream.read(&mut buffer).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
        })
        .await;
        assert!(
            closed.is_ok(),
            "failed VLESS handshake must not wait for the 10 s drain"
        );

        let released = tokio::time::timeout(Duration::from_secs(1), async {
            while limit.active() != 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        assert!(released.is_ok(), "connection permit must be released");
        cancel.cancel();
        listener.wait().await;
    }

    #[test]
    fn early_data_decodes_base64url() {
        let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b"hello");
        assert_eq!(
            decode_early_data(&raw, 2048).unwrap(),
            Some(b"hello".to_vec())
        );
        assert!(decode_early_data(&raw, 2).is_err());
    }

    #[tokio::test]
    async fn websocket_vless_tcp_and_early_data() {
        let uuid = Uuid::new_v4();
        let echo = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let echo_port = echo.local_addr().unwrap().port();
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

        let manager = TlsManager::new();
        let node = node_fixture();
        manager.apply_node(&node, &runtime()).unwrap();
        let config =
            Arc::new(ListenerConfig::from_node(&node, &runtime(), &manager, None).unwrap());
        let cancel = CancellationToken::new();
        let listener = NodeListener::start(
            config,
            vless_context(uuid),
            cancel.clone(),
            TaskTracker::new(),
        )
        .await
        .unwrap();
        let port = listener.local_addr.port();
        let early = ipv4_request(uuid, 1, echo_port, b"hello");
        let early_raw = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&early);
        let mut request = format!("ws://127.0.0.1:{port}/cdn-api")
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert("Host", HeaderValue::from_static("example.com"));
        request.headers_mut().insert(
            "Sec-WebSocket-Protocol",
            HeaderValue::from_str(&early_raw).unwrap(),
        );
        let (mut ws, response) = tokio_tungstenite::connect_async(request).await.unwrap();
        assert_eq!(
            response
                .headers()
                .get("sec-websocket-protocol")
                .unwrap()
                .to_str()
                .unwrap(),
            early_raw
        );
        let mut received = Vec::new();
        while received.len() < 7 {
            let Some(message) = ws.next().await else {
                break;
            };
            let Ok(Message::Binary(data)) = message else {
                continue;
            };
            received.extend_from_slice(&data);
        }
        assert_eq!(&received[..2], &[0, 0]);
        assert_eq!(&received[2..7], b"hello");
        ws.send(Message::Binary(b"world".to_vec().into()))
            .await
            .unwrap();
        let mut received = Vec::new();
        while received.len() < 5 {
            let Some(message) = ws.next().await else {
                break;
            };
            let Ok(Message::Binary(data)) = message else {
                continue;
            };
            received.extend_from_slice(&data);
        }
        assert_eq!(&received[..5], b"world");
        drop(ws);
        cancel.cancel();
        listener.wait().await;
    }

    #[tokio::test]
    async fn xhttp_bridge_accepts_tcp_rejects_udp_and_unknown_uuid() {
        use crate::bridge::{BridgeConfig, BridgeListener};

        let uuid = Uuid::new_v4();
        let echo = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let echo_port = echo.local_addr().unwrap().port();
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

        let config = Arc::new(BridgeConfig {
            bind: "127.0.0.1:0".parse().unwrap(),
            connection_limit: None,
            fallback: false,
            tcp_keepalive: Duration::ZERO,
        });
        let cancel = CancellationToken::new();
        let bridge = BridgeListener::start(
            config,
            vless_context(uuid),
            cancel.clone(),
            TaskTracker::new(),
        )
        .await
        .unwrap();
        let port = bridge.local_addr.port();

        let mut tcp = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        tcp.write_all(&ipv4_request(uuid, 1, echo_port, b"bridge-tcp"))
            .await
            .unwrap();
        let mut response = [0u8; 12];
        tcp.read_exact(&mut response).await.unwrap();
        assert_eq!(&response[..2], &[0, 0]);
        assert_eq!(&response[2..], b"bridge-tcp");

        let mut udp = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        udp.write_all(&ipv4_request(uuid, 2, echo_port, &[]))
            .await
            .unwrap();
        let mut buffer = [0u8; 1];
        assert_eq!(udp.read(&mut buffer).await.unwrap_or(0), 0);

        let mut unknown = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        unknown
            .write_all(&ipv4_request(Uuid::new_v4(), 1, echo_port, b"x"))
            .await
            .unwrap();
        assert_eq!(unknown.read(&mut buffer).await.unwrap_or(0), 0);

        cancel.cancel();
        bridge.wait().await;
    }

    #[tokio::test]
    async fn websocket_large_bidirectional_transfer_does_not_deadlock() {
        let uuid = Uuid::new_v4();
        let echo = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let echo_port = echo.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut stream, _) = echo.accept().await.unwrap();
            let mut buffer = [0u8; 32768];
            loop {
                let read = match stream.read(&mut buffer).await {
                    Ok(0) | Err(_) => break,
                    Ok(read) => read,
                };
                if stream.write_all(&buffer[..read]).await.is_err() {
                    break;
                }
            }
        });
        let manager = TlsManager::new();
        let node = node_fixture();
        manager.apply_node(&node, &runtime()).unwrap();
        let config =
            Arc::new(ListenerConfig::from_node(&node, &runtime(), &manager, None).unwrap());
        let cancel = CancellationToken::new();
        let listener = NodeListener::start(
            config,
            vless_context(uuid),
            cancel.clone(),
            TaskTracker::new(),
        )
        .await
        .unwrap();
        let port = listener.local_addr.port();
        let mut request = format!("ws://127.0.0.1:{port}/cdn-api")
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert("Host", HeaderValue::from_static("example.com"));
        let (mut ws, _) = tokio_tungstenite::connect_async(request).await.unwrap();
        let payload: Vec<u8> = (0..512_000u32).map(|index| index as u8).collect();
        let mut bytes = ipv4_request(uuid, 1, echo_port, b"");
        bytes.extend_from_slice(&payload);
        ws.send(Message::Binary(bytes.into())).await.unwrap();
        let mut received = Vec::new();
        let result = tokio::time::timeout(Duration::from_secs(10), async {
            while received.len() < payload.len() + 2 {
                let message = ws.next().await.unwrap().unwrap();
                if let Message::Binary(data) = message {
                    received.extend_from_slice(&data);
                }
            }
        })
        .await;
        assert!(result.is_ok(), "large websocket transfer deadlocked");
        assert_eq!(&received[..2], &[0, 0]);
        assert_eq!(&received[2..], payload.as_slice());
        drop(ws);
        cancel.cancel();
        listener.wait().await;
    }

    #[tokio::test]
    async fn websocket_bidirectional_streaming_does_not_deadlock() {
        let uuid = Uuid::new_v4();
        let echo = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let echo_port = echo.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut stream, _) = echo.accept().await.unwrap();
            let mut buffer = [0u8; 16384];
            loop {
                let read = match stream.read(&mut buffer).await {
                    Ok(0) | Err(_) => break,
                    Ok(read) => read,
                };
                if stream.write_all(&buffer[..read]).await.is_err() {
                    break;
                }
            }
        });
        let manager = TlsManager::new();
        let node = node_fixture();
        manager.apply_node(&node, &runtime()).unwrap();
        let config =
            Arc::new(ListenerConfig::from_node(&node, &runtime(), &manager, None).unwrap());
        let cancel = CancellationToken::new();
        let listener = NodeListener::start(
            config,
            vless_context(uuid),
            cancel.clone(),
            TaskTracker::new(),
        )
        .await
        .unwrap();
        let port = listener.local_addr.port();
        let mut request = format!("ws://127.0.0.1:{port}/cdn-api")
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert("Host", HeaderValue::from_static("example.com"));
        let (ws, _) = tokio_tungstenite::connect_async(request).await.unwrap();
        let (mut ws_sink, mut ws_stream) = ws.split();
        let payload: Vec<u8> = (0..1_048_576u32).map(|index| index as u8).collect();
        let mut first = ipv4_request(uuid, 1, echo_port, b"");
        first.extend_from_slice(&payload);
        let writer = tokio::spawn(async move {
            for chunk in first.chunks(32 * 1024) {
                ws_sink
                    .send(Message::Binary(chunk.to_vec().into()))
                    .await
                    .unwrap();
            }
            ws_sink
        });
        let result = tokio::time::timeout(Duration::from_secs(20), async {
            let mut received = Vec::new();
            while received.len() < payload.len() + 2 {
                let message = ws_stream.next().await.unwrap().unwrap();
                if let Message::Binary(data) = message {
                    received.extend_from_slice(&data);
                }
            }
            received
        })
        .await;
        let received = result.expect("bidirectional websocket transfer deadlocked");
        assert_eq!(&received[..2], &[0, 0]);
        assert_eq!(&received[2..], payload.as_slice());
        let sink = writer.await.unwrap();
        drop(sink);
        drop(ws_stream);
        cancel.cancel();
        listener.wait().await;
    }

    #[tokio::test]
    async fn connection_limit_rejects_extra_connections() {
        let manager = TlsManager::new();
        let node = node_fixture();
        manager.apply_node(&node, &runtime()).unwrap();
        let mut runtime = runtime();
        runtime.max_connections = 1;
        let config = Arc::new(
            ListenerConfig::from_node(
                &node,
                &runtime,
                &manager,
                Some(Arc::new(ConnectionLimiter::new(1))),
            )
            .unwrap(),
        );
        let cancel = CancellationToken::new();
        let listener = NodeListener::start(
            config,
            vless_context(Uuid::new_v4()),
            cancel.clone(),
            TaskTracker::new(),
        )
        .await
        .unwrap();
        let port = listener.local_addr.port();
        let mut first = format!("ws://127.0.0.1:{port}/cdn-api")
            .into_client_request()
            .unwrap();
        first
            .headers_mut()
            .insert("Host", HeaderValue::from_static("example.com"));
        let (first_ws, _) = tokio_tungstenite::connect_async(first).await.unwrap();
        let mut second = format!("ws://127.0.0.1:{port}/cdn-api")
            .into_client_request()
            .unwrap();
        second
            .headers_mut()
            .insert("Host", HeaderValue::from_static("example.com"));
        assert!(tokio_tungstenite::connect_async(second).await.is_err());
        drop(first_ws);
        cancel.cancel();
        listener.wait().await;
    }

    #[tokio::test]
    async fn oversized_websocket_headers_are_rejected() {
        let manager = TlsManager::new();
        let node = node_fixture();
        manager.apply_node(&node, &runtime()).unwrap();
        let mut runtime = runtime();
        runtime.ws_max_header_bytes = 1024;
        let config = Arc::new(ListenerConfig::from_node(&node, &runtime, &manager, None).unwrap());
        let cancel = CancellationToken::new();
        let listener = NodeListener::start(
            config,
            vless_context(Uuid::new_v4()),
            cancel.clone(),
            TaskTracker::new(),
        )
        .await
        .unwrap();
        let port = listener.local_addr.port();
        let request = format!("ws://127.0.0.1:{port}/cdn-api")
            .into_client_request()
            .unwrap();
        let mut request = request;
        request
            .headers_mut()
            .insert("Cookie", HeaderValue::from_str(&"a".repeat(4096)).unwrap());
        assert!(tokio_tungstenite::connect_async(request).await.is_err());
        cancel.cancel();
        listener.wait().await;
    }

    #[tokio::test]
    async fn heartbeat_closes_silent_peer() {
        let manager = TlsManager::new();
        let node = node_fixture();
        manager.apply_node(&node, &runtime()).unwrap();
        let mut runtime = runtime();
        runtime.ws_heartbeat_secs = 1;
        runtime.drain_timeout_secs = 1;
        let config = Arc::new(ListenerConfig::from_node(&node, &runtime, &manager, None).unwrap());
        let cancel = CancellationToken::new();
        let listener = NodeListener::start(
            config,
            vless_context(Uuid::new_v4()),
            cancel.clone(),
            TaskTracker::new(),
        )
        .await
        .unwrap();
        let port = listener.local_addr.port();
        let mut request = format!("ws://127.0.0.1:{port}/cdn-api")
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert("Host", HeaderValue::from_static("example.com"));
        let (mut ws, _) = tokio_tungstenite::connect_async(request).await.unwrap();
        tokio::time::sleep(Duration::from_millis(3500)).await;
        let mut closed = false;
        for _ in 0..5 {
            match tokio::time::timeout(Duration::from_secs(1), ws.next()).await {
                Ok(Some(Ok(Message::Ping(_)))) => continue,
                Ok(None | Some(Ok(Message::Close(_))) | Some(Err(_))) => {
                    closed = true;
                    break;
                }
                Ok(Some(Ok(_))) => continue,
                Err(_) => break,
            }
        }
        assert!(closed, "heartbeat did not close the silent peer");
        cancel.cancel();
        listener.wait().await;
    }

    #[tokio::test]
    async fn shared_connection_limit_spans_listeners() {
        let manager = TlsManager::new();
        let node = node_fixture();
        manager.apply_node(&node, &runtime()).unwrap();
        let limit = Some(Arc::new(ConnectionLimiter::new(1)));
        let first_config = Arc::new(
            ListenerConfig::from_node(&node, &runtime(), &manager, limit.clone()).unwrap(),
        );
        let second_config =
            Arc::new(ListenerConfig::from_node(&node, &runtime(), &manager, limit).unwrap());
        let cancel = CancellationToken::new();
        let first = NodeListener::start(
            first_config,
            vless_context(Uuid::new_v4()),
            cancel.child_token(),
            TaskTracker::new(),
        )
        .await
        .unwrap();
        let second = NodeListener::start(
            second_config,
            vless_context(Uuid::new_v4()),
            cancel.child_token(),
            TaskTracker::new(),
        )
        .await
        .unwrap();
        let connect = |port: u16| {
            let mut request = format!("ws://127.0.0.1:{port}/cdn-api")
                .into_client_request()
                .unwrap();
            request
                .headers_mut()
                .insert("Host", HeaderValue::from_static("example.com"));
            tokio_tungstenite::connect_async(request)
        };
        let (first_ws, _) = connect(first.local_addr.port()).await.unwrap();
        assert!(connect(second.local_addr.port()).await.is_err());
        drop(first_ws);
        cancel.cancel();
        first.wait().await;
        second.wait().await;
    }

    #[tokio::test]
    async fn node_shutdown_closes_inflight_connections() {
        let manager = TlsManager::new();
        let node = node_fixture();
        manager.apply_node(&node, &runtime()).unwrap();
        let config =
            Arc::new(ListenerConfig::from_node(&node, &runtime(), &manager, None).unwrap());
        let context = vless_context(Uuid::new_v4());
        let node_cancel = context.cancel.clone();
        let listener_cancel = CancellationToken::new();
        let listener =
            NodeListener::start(config, context, listener_cancel.clone(), TaskTracker::new())
                .await
                .unwrap();
        let port = listener.local_addr.port();
        let mut request = format!("ws://127.0.0.1:{port}/cdn-api")
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert("Host", HeaderValue::from_static("example.com"));
        let (mut ws, _) = tokio_tungstenite::connect_async(request).await.unwrap();
        node_cancel.cancel();
        let closed = tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .expect("connection survived node shutdown");
        assert!(matches!(
            closed,
            None | Some(Ok(Message::Close(_))) | Some(Err(_))
        ));
        listener_cancel.cancel();
        listener.wait().await;
    }

    #[tokio::test]
    async fn listener_update_swaps_config_in_place() {
        let echo = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let echo_port = echo.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = echo.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buffer = [0u8; 4096];
                    loop {
                        let read = match stream.read(&mut buffer).await {
                            Ok(0) | Err(_) => break,
                            Ok(read) => read,
                        };
                        if stream.write_all(&buffer[..read]).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });
        let uuid = Uuid::new_v4();
        let manager = TlsManager::new();
        let node = node_fixture();
        manager.apply_node(&node, &runtime()).unwrap();
        let config =
            Arc::new(ListenerConfig::from_node(&node, &runtime(), &manager, None).unwrap());
        let cancel = CancellationToken::new();
        let listener = NodeListener::start(
            config,
            vless_context(uuid),
            cancel.child_token(),
            TaskTracker::new(),
        )
        .await
        .unwrap();
        let port = listener.local_addr.port();
        let mut request = format!("ws://127.0.0.1:{port}/cdn-api")
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert("Host", HeaderValue::from_static("example.com"));
        let (mut ws, _) = tokio_tungstenite::connect_async(request).await.unwrap();
        let bytes = ipv4_request(uuid, 1, echo_port, b"hello");
        ws.send(Message::Binary(bytes.into())).await.unwrap();
        let mut header_and_echo = Vec::new();
        while header_and_echo.len() < 7 {
            if let Some(Ok(Message::Binary(data))) = ws.next().await {
                header_and_echo.extend_from_slice(&data);
            }
        }
        assert_eq!(&header_and_echo[2..7], b"hello");

        let mut updated = node_fixture();
        updated.network_settings.as_mut().unwrap().path = "/new-api".to_owned();
        let new_config =
            Arc::new(ListenerConfig::from_node(&updated, &runtime(), &manager, None).unwrap());
        listener.update(new_config, vless_context(uuid));
        assert_eq!(listener.local_addr.port(), port);

        ws.send(Message::Binary(b"world".to_vec().into()))
            .await
            .unwrap();
        let mut echo = Vec::new();
        while echo.len() < 5 {
            if let Some(Ok(Message::Binary(data))) = ws.next().await {
                echo.extend_from_slice(&data);
            }
        }
        assert_eq!(&echo[..5], b"world");

        let mut old_path = format!("ws://127.0.0.1:{port}/cdn-api")
            .into_client_request()
            .unwrap();
        old_path
            .headers_mut()
            .insert("Host", HeaderValue::from_static("example.com"));
        assert!(tokio_tungstenite::connect_async(old_path).await.is_err());
        let mut new_path = format!("ws://127.0.0.1:{port}/new-api")
            .into_client_request()
            .unwrap();
        new_path
            .headers_mut()
            .insert("Host", HeaderValue::from_static("example.com"));
        let (new_ws, _) = tokio_tungstenite::connect_async(new_path).await.unwrap();
        drop(new_ws);
        drop(ws);
        cancel.cancel();
        listener.wait().await;
    }

    #[tokio::test]
    async fn capability_required_rejects_invalid_handshakes_with_404() {
        let (listener, cancel) =
            start_capability_listener(capability_node(CapabilityMode::Required), None).await;
        let port = listener.local_addr.port();
        let host = "example.com";

        assert_eq!(
            websocket_status(capability_request(port, "/cdn-api", host)).await,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            capability_status(capability_request(port, "/cdn-api", host), "v1.bad.bad").await,
            StatusCode::NOT_FOUND
        );

        let now = unix_time_now();
        let wrong_secret = capability_request(port, "/cdn-api", host);
        let wrong_secret_token = mint_capability_token(
            &[0x55; 32],
            "current",
            10,
            host,
            "/cdn-api",
            wrong_secret
                .headers()
                .get("sec-websocket-key")
                .and_then(|value| value.to_str().ok())
                .unwrap(),
            now,
            now + 300,
            rand::random(),
        )
        .unwrap();
        assert_eq!(
            capability_status(wrong_secret, &wrong_secret_token).await,
            StatusCode::NOT_FOUND
        );

        let expired = capability_request(port, "/cdn-api", host);
        let expired_token = sign_capability_request(&expired, "current", 10, now - 600, now - 301);
        assert_eq!(
            capability_status(expired, &expired_token).await,
            StatusCode::NOT_FOUND
        );

        let replay = capability_request(port, "/cdn-api", host);
        let replay_token = sign_capability_request(&replay, "current", 10, now, now + 300);
        assert_eq!(
            capability_status(replay.clone(), &replay_token).await,
            StatusCode::SWITCHING_PROTOCOLS
        );
        assert_eq!(
            capability_status(replay, &replay_token).await,
            StatusCode::NOT_FOUND
        );

        let cross_host = capability_request(port, "/cdn-api", host);
        let cross_host_token = sign_capability_request(&cross_host, "current", 10, now, now + 300);
        let mut cross_host = cross_host;
        cross_host
            .headers_mut()
            .insert("Host", HeaderValue::from_static("evil.example.com"));
        assert_eq!(
            capability_status(cross_host, &cross_host_token).await,
            StatusCode::NOT_FOUND
        );

        let cross_path = capability_request(port, "/cdn-api", host);
        let cross_path_token = sign_capability_request(&cross_path, "current", 10, now, now + 300);
        let mut cross_path = capability_request(port, "/other", host);
        cross_path.headers_mut().insert(
            "X-Wxmuma-Capability",
            HeaderValue::from_str(&cross_path_token).unwrap(),
        );
        assert_eq!(websocket_status(cross_path).await, StatusCode::NOT_FOUND);

        let cross_key = capability_request(port, "/cdn-api", host);
        let cross_key_token = sign_capability_request(&cross_key, "current", 10, now, now + 300);
        let mut cross_key = cross_key;
        cross_key.headers_mut().insert(
            "Sec-WebSocket-Key",
            HeaderValue::from_static("AAECAwQFBgcICQoLDA0ODg=="),
        );
        assert_eq!(
            capability_status(cross_key, &cross_key_token).await,
            StatusCode::NOT_FOUND
        );

        let cross_node = capability_request(port, "/cdn-api", host);
        let cross_node_token = sign_capability_request(&cross_node, "current", 11, now, now + 300);
        assert_eq!(
            capability_status(cross_node, &cross_node_token).await,
            StatusCode::NOT_FOUND
        );

        let tampered = capability_request(port, "/cdn-api", host);
        let tampered_token = sign_capability_request(&tampered, "current", 10, now, now + 300);
        let mut tampered_parts = tampered_token.split('.');
        let version = tampered_parts.next().unwrap();
        let payload = tampered_parts.next().unwrap();
        let mac = tampered_parts.next().unwrap();
        let replacement = if mac.starts_with('A') { "B" } else { "A" };
        let tampered_token = format!("{version}.{payload}.{replacement}{}", &mac[1..]);
        assert_eq!(
            capability_status(tampered, &tampered_token).await,
            StatusCode::NOT_FOUND
        );

        let mut duplicate = capability_request(port, "/cdn-api", host);
        let duplicate_token = sign_capability_request(&duplicate, "current", 10, now, now + 300);
        duplicate.headers_mut().append(
            "X-Wxmuma-Capability",
            HeaderValue::from_str(&duplicate_token).unwrap(),
        );
        duplicate.headers_mut().append(
            "X-Wxmuma-Capability",
            HeaderValue::from_str(&duplicate_token).unwrap(),
        );
        assert_eq!(websocket_status(duplicate).await, StatusCode::NOT_FOUND);

        let mut early = capability_request(port, "/cdn-api", host);
        let early_token = sign_capability_request(&early, "current", 10, now, now + 300);
        early.headers_mut().insert(
            "Sec-WebSocket-Protocol",
            HeaderValue::from_static("aGVsbG8"),
        );
        assert_eq!(
            capability_status(early, &early_token).await,
            StatusCode::NOT_FOUND
        );

        let valid = capability_request(port, "/cdn-api", host);
        let valid_token = sign_capability_request(&valid, "current", 10, now, now + 300);
        assert_eq!(
            capability_status(valid, &valid_token).await,
            StatusCode::SWITCHING_PROTOCOLS
        );

        cancel.cancel();
        listener.wait().await;
    }

    async fn capability_rejection_response(
        mut request: Request<()>,
        token: Option<&str>,
    ) -> (StatusCode, Option<Vec<u8>>, Option<String>, Option<String>) {
        if let Some(token) = token {
            request
                .headers_mut()
                .insert("X-Wxmuma-Capability", HeaderValue::from_str(token).unwrap());
        }
        match tokio_tungstenite::connect_async(request).await {
            Ok((_, response)) => (response.status(), None, None, None),
            Err(Error::Http(response)) => {
                let status = response.status();
                let body = response.body().clone();
                let header = |name: &str| {
                    response
                        .headers()
                        .get(name)
                        .and_then(|value| value.to_str().ok())
                        .map(str::to_owned)
                };
                (
                    status,
                    body,
                    header("content-type"),
                    header("content-length"),
                )
            }
            Err(error) => panic!("unexpected WebSocket error: {error}"),
        }
    }

    #[tokio::test]
    async fn capability_rejections_share_uniform_404_body_and_headers() {
        let (listener, cancel) =
            start_capability_listener(capability_node(CapabilityMode::Required), None).await;
        let port = listener.local_addr.port();
        let host = "example.com";
        let now = unix_time_now();
        let mut responses = Vec::new();

        responses.push(
            capability_rejection_response(capability_request(port, "/cdn-api", host), None).await,
        );
        responses.push(
            capability_rejection_response(
                capability_request(port, "/cdn-api", host),
                Some("v1.bad.bad"),
            )
            .await,
        );

        let wrong = capability_request(port, "/cdn-api", host);
        let key = wrong
            .headers()
            .get("sec-websocket-key")
            .and_then(|value| value.to_str().ok())
            .unwrap();
        let wrong_token = mint_capability_token(
            &[0x55; 32],
            "current",
            10,
            host,
            "/cdn-api",
            key,
            now,
            now + 300,
            rand::random(),
        )
        .unwrap();
        responses.push(capability_rejection_response(wrong, Some(&wrong_token)).await);

        let expired = capability_request(port, "/cdn-api", host);
        let expired_token = sign_capability_request(&expired, "current", 10, now - 600, now - 301);
        responses.push(capability_rejection_response(expired, Some(&expired_token)).await);

        let signing = capability_request(port, "/cdn-api", host);
        let path_token = sign_capability_request(&signing, "current", 10, now, now + 300);
        responses.push(
            capability_rejection_response(
                capability_request(port, "/other", host),
                Some(&path_token),
            )
            .await,
        );

        let mut early = capability_request(port, "/cdn-api", host);
        early.headers_mut().insert(
            "Sec-WebSocket-Protocol",
            HeaderValue::from_static("aGVsbG8"),
        );
        let early_token = sign_capability_request(&early, "current", 10, now, now + 300);
        responses.push(capability_rejection_response(early, Some(&early_token)).await);

        let replay = capability_request(port, "/cdn-api", host);
        let replay_token = sign_capability_request(&replay, "current", 10, now, now + 300);
        let (first_status, _, _, _) =
            capability_rejection_response(replay.clone(), Some(&replay_token)).await;
        assert_eq!(first_status, StatusCode::SWITCHING_PROTOCOLS);
        responses.push(capability_rejection_response(replay, Some(&replay_token)).await);

        let first = &responses[0];
        assert_eq!(first.0, StatusCode::NOT_FOUND);
        assert_eq!(first.1.as_deref(), Some(b"not found".as_slice()));
        for response in &responses[1..] {
            assert_eq!(response, first);
        }

        cancel.cancel();
        listener.wait().await;
    }

    #[tokio::test]
    async fn capability_optional_and_off_preserve_legacy_clients() {
        let (listener, cancel) =
            start_capability_listener(capability_node(CapabilityMode::Optional), None).await;
        let port = listener.local_addr.port();
        let host = "example.com";
        assert_eq!(
            websocket_status(capability_request(port, "/cdn-api", host)).await,
            StatusCode::SWITCHING_PROTOCOLS
        );
        assert_eq!(
            capability_status(capability_request(port, "/cdn-api", host), "bad").await,
            StatusCode::NOT_FOUND
        );
        let valid = capability_request(port, "/cdn-api", host);
        let now = unix_time_now();
        let token = sign_capability_request(&valid, "current", 10, now, now + 300);
        assert_eq!(
            capability_status(valid, &token).await,
            StatusCode::SWITCHING_PROTOCOLS
        );

        let manager = TlsManager::new();
        let off_node = capability_node(CapabilityMode::Off);
        manager.apply_node(&off_node, &runtime()).unwrap();
        let off_config =
            Arc::new(ListenerConfig::from_node(&off_node, &runtime(), &manager, None).unwrap());
        listener.update(off_config, vless_context(Uuid::new_v4()));
        assert_eq!(
            websocket_status(capability_request(port, "/cdn-api", host)).await,
            StatusCode::SWITCHING_PROTOCOLS
        );
        assert_eq!(
            capability_status(capability_request(port, "/cdn-api", host), "bad").await,
            StatusCode::SWITCHING_PROTOCOLS
        );

        cancel.cancel();
        listener.wait().await;
    }

    #[tokio::test]
    async fn capability_owner_node_id_allows_child_listener() {
        let mut node = capability_node(CapabilityMode::Required);
        node.id = 11;
        node.network_settings
            .as_mut()
            .unwrap()
            .capability
            .as_mut()
            .unwrap()
            .node_id = Some(10);
        let (listener, cancel) = start_capability_listener(node, None).await;
        let port = listener.local_addr.port();
        let host = "example.com";
        let now = unix_time_now();

        let owner_request = capability_request(port, "/cdn-api", host);
        let owner_token = sign_capability_request(&owner_request, "current", 10, now, now + 300);
        assert_eq!(
            capability_status(owner_request, &owner_token).await,
            StatusCode::SWITCHING_PROTOCOLS
        );

        let child_request = capability_request(port, "/cdn-api", host);
        let child_token = sign_capability_request(&child_request, "current", 11, now, now + 300);
        assert_eq!(
            capability_status(child_request, &child_token).await,
            StatusCode::NOT_FOUND
        );

        cancel.cancel();
        listener.wait().await;
    }

    #[tokio::test]
    async fn capability_invalid_update_keeps_previous_listener() {
        let (listener, cancel) =
            start_capability_listener(capability_node(CapabilityMode::Required), None).await;
        let port = listener.local_addr.port();
        let host = "example.com";

        let mut invalid = capability_node(CapabilityMode::Required);
        invalid
            .network_settings
            .as_mut()
            .unwrap()
            .capability
            .as_mut()
            .unwrap()
            .current
            .as_mut()
            .unwrap()
            .secret = "AA".to_owned();
        let manager = TlsManager::new();
        manager.apply_node(&invalid, &runtime()).unwrap();
        assert!(ListenerConfig::from_node(&invalid, &runtime(), &manager, None).is_err());

        assert_eq!(
            websocket_status(capability_request(port, "/cdn-api", host)).await,
            StatusCode::NOT_FOUND
        );
        let request = capability_request(port, "/cdn-api", host);
        let now = unix_time_now();
        let token = sign_capability_request(&request, "current", 10, now, now + 300);
        assert_eq!(
            capability_status(request, &token).await,
            StatusCode::SWITCHING_PROTOCOLS
        );
        cancel.cancel();
        listener.wait().await;
    }

    #[tokio::test]
    async fn capability_replay_state_survives_listener_update() {
        let node = capability_node(CapabilityMode::Required);
        let (listener, cancel) = start_capability_listener(node.clone(), None).await;
        let port = listener.local_addr.port();
        let request = capability_request(port, "/cdn-api", "example.com");
        let now = unix_time_now();
        let token = sign_capability_request(&request, "current", 10, now, now + 300);
        assert_eq!(
            capability_status(request.clone(), &token).await,
            StatusCode::SWITCHING_PROTOCOLS
        );

        let manager = TlsManager::new();
        manager.apply_node(&node, &runtime()).unwrap();
        let config =
            Arc::new(ListenerConfig::from_node(&node, &runtime(), &manager, None).unwrap());
        listener.update(config, vless_context(Uuid::new_v4()));
        assert_eq!(
            capability_status(request, &token).await,
            StatusCode::NOT_FOUND
        );
        cancel.cancel();
        listener.wait().await;
    }

    #[tokio::test]
    async fn capability_nonce_concurrency_allows_only_one_upgrade() {
        let (listener, cancel) =
            start_capability_listener(capability_node(CapabilityMode::Required), None).await;
        let port = listener.local_addr.port();
        let request = capability_request(port, "/cdn-api", "example.com");
        let now = unix_time_now();
        let token = sign_capability_request(&request, "current", 10, now, now + 300);
        let mut tasks = Vec::new();
        for _ in 0..16 {
            let request = request.clone();
            let token = token.clone();
            tasks.push(tokio::spawn(async move {
                capability_status(request, &token).await
            }));
        }
        let mut upgrades = 0;
        for task in tasks {
            if task.await.unwrap() == StatusCode::SWITCHING_PROTOCOLS {
                upgrades += 1;
            }
        }
        assert_eq!(upgrades, 1);
        cancel.cancel();
        listener.wait().await;
    }

    #[tokio::test]
    async fn capability_full_nonce_table_fails_closed() {
        let (listener, cancel) =
            start_capability_listener(capability_node(CapabilityMode::Required), Some(1)).await;
        let port = listener.local_addr.port();
        let host = "example.com";
        let now = unix_time_now();
        let first = capability_request(port, "/cdn-api", host);
        let first_token = sign_capability_request(&first, "current", 10, now, now + 300);
        assert_eq!(
            capability_status(first, &first_token).await,
            StatusCode::SWITCHING_PROTOCOLS
        );
        let second = capability_request(port, "/cdn-api", host);
        let second_token = sign_capability_request(&second, "current", 10, now, now + 300);
        assert_eq!(
            capability_status(second, &second_token).await,
            StatusCode::NOT_FOUND
        );
        cancel.cancel();
        listener.wait().await;
    }

    #[tokio::test]
    async fn capability_key_rotation_accepts_current_and_previous() {
        let mut node = capability_node(CapabilityMode::Required);
        node.network_settings
            .as_mut()
            .unwrap()
            .capability
            .as_mut()
            .unwrap()
            .previous = Some(crate::capability::CapabilityKey {
            kid: "old".to_owned(),
            secret: CAPABILITY_SECRET.to_owned(),
        });
        let (listener, cancel) = start_capability_listener(node, None).await;
        let port = listener.local_addr.port();
        let host = "example.com";
        let now = unix_time_now();
        for kid in ["current", "old"] {
            let request = capability_request(port, "/cdn-api", host);
            let token = sign_capability_request(&request, kid, 10, now, now + 300);
            assert_eq!(
                capability_status(request, &token).await,
                StatusCode::SWITCHING_PROTOCOLS
            );
        }

        let mut rotated = capability_node(CapabilityMode::Required);
        let capability = rotated
            .network_settings
            .as_mut()
            .unwrap()
            .capability
            .as_mut()
            .unwrap();
        capability.previous = Some(crate::capability::CapabilityKey {
            kid: "current".to_owned(),
            secret: CAPABILITY_SECRET.to_owned(),
        });
        capability.current = Some(crate::capability::CapabilityKey {
            kid: "new".to_owned(),
            secret: CAPABILITY_SECRET.to_owned(),
        });
        let manager = TlsManager::new();
        manager.apply_node(&rotated, &runtime()).unwrap();
        let config =
            Arc::new(ListenerConfig::from_node(&rotated, &runtime(), &manager, None).unwrap());
        listener.update(config, vless_context(Uuid::new_v4()));

        let request = capability_request(port, "/cdn-api", host);
        let old_token = sign_capability_request(&request, "old", 10, now, now + 300);
        assert_eq!(
            capability_status(request, &old_token).await,
            StatusCode::NOT_FOUND
        );
        for kid in ["current", "new"] {
            let request = capability_request(port, "/cdn-api", host);
            let token = sign_capability_request(&request, kid, 10, now, now + 300);
            assert_eq!(
                capability_status(request, &token).await,
                StatusCode::SWITCHING_PROTOCOLS
            );
        }
        cancel.cancel();
        listener.wait().await;
    }

    #[tokio::test]
    async fn wrong_path_and_host_are_rejected() {
        let manager = TlsManager::new();
        let node = node_fixture();
        manager.apply_node(&node, &runtime()).unwrap();
        let config =
            Arc::new(ListenerConfig::from_node(&node, &runtime(), &manager, None).unwrap());
        let cancel = CancellationToken::new();
        let listener = NodeListener::start(
            config,
            vless_context(Uuid::new_v4()),
            cancel.clone(),
            TaskTracker::new(),
        )
        .await
        .unwrap();
        let port = listener.local_addr.port();
        let request = format!("ws://127.0.0.1:{port}/wrong")
            .into_client_request()
            .unwrap();
        assert!(tokio_tungstenite::connect_async(request).await.is_err());
        let mut request = format!("ws://127.0.0.1:{port}/cdn-api")
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert("Host", HeaderValue::from_static("evil.example.com"));
        assert!(tokio_tungstenite::connect_async(request).await.is_err());
        cancel.cancel();
        listener.wait().await;
    }

    async fn websocket_pair() -> (
        tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>,
    ) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let client = tokio::spawn(async move {
            let (ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/"))
                .await
                .unwrap();
            ws
        });
        let (stream, _) = listener.accept().await.unwrap();
        let server = tokio_tungstenite::accept_async(stream).await.unwrap();
        (client.await.unwrap(), server)
    }

    #[tokio::test]
    async fn websocket_origin_fin_does_not_truncate_client_tail() {
        let (mut client_ws, server_ws) = websocket_pair().await;
        let (app, pump) = ws_to_io(server_ws, 32 * 1024, Duration::ZERO, Duration::from_secs(2));
        let (mut app_reader, mut app_writer) = tokio::io::split(app);

        client_ws
            .send(Message::Binary(b"hello".to_vec().into()))
            .await
            .unwrap();
        let mut first = [0u8; 5];
        app_reader.read_exact(&mut first).await.unwrap();
        assert_eq!(&first, b"hello");

        // Origin FIN: the app write side shuts down while the client is still
        // uploading; the WS pump must send Close but keep reading the tail.
        app_writer.shutdown().await.unwrap();
        client_ws
            .send(Message::Binary(b"tail-1".to_vec().into()))
            .await
            .unwrap();
        client_ws
            .send(Message::Binary(b"tail-2".to_vec().into()))
            .await
            .unwrap();
        let mut tail = [0u8; 12];
        tokio::time::timeout(Duration::from_secs(2), app_reader.read_exact(&mut tail))
            .await
            .expect("tail upload must not be truncated")
            .unwrap();
        assert_eq!(&tail, b"tail-1tail-2");

        // Client confirms the Close frame; the pump then finishes.
        let _ = tokio::time::timeout(Duration::from_secs(2), client_ws.next()).await;
        tokio::time::timeout(Duration::from_secs(3), pump)
            .await
            .expect("pump must stop after the close handshake")
            .expect("pump task must not panic");
    }

    #[tokio::test]
    async fn websocket_client_close_keeps_last_upload() {
        let (mut client_ws, server_ws) = websocket_pair().await;
        let (app, pump) = ws_to_io(server_ws, 32 * 1024, Duration::ZERO, Duration::from_secs(2));
        let (mut app_reader, _app_writer) = tokio::io::split(app);

        client_ws
            .send(Message::Binary(b"last".to_vec().into()))
            .await
            .unwrap();
        client_ws.close(None).await.unwrap();

        let mut last = [0u8; 4];
        tokio::time::timeout(Duration::from_secs(2), app_reader.read_exact(&mut last))
            .await
            .expect("final upload before Close must be delivered")
            .unwrap();
        assert_eq!(&last, b"last");
        // EOF after the client Close.
        let mut extra = [0u8; 1];
        assert_eq!(app_reader.read(&mut extra).await.unwrap(), 0);
        tokio::time::timeout(Duration::from_secs(3), pump)
            .await
            .expect("pump must finish after the client close")
            .expect("pump task must not panic");
    }

    #[tokio::test]
    async fn websocket_client_close_converges_without_waiting_for_drain() {
        let (mut client_ws, server_ws) = websocket_pair().await;
        // A 5 s drain: convergence after a client Close must not wait for it.
        let (app, pump) = ws_to_io(server_ws, 32 * 1024, Duration::ZERO, Duration::from_secs(5));
        // Keep the origin side idle (no EOF) by holding both halves.
        let (_app_reader, _app_writer) = tokio::io::split(app);

        let started = std::time::Instant::now();
        client_ws.close(None).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), pump)
            .await
            .expect("pump must converge after the client Close")
            .expect("pump task must not panic");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "Close must reply and converge promptly, not wait for drain: {:?}",
            started.elapsed()
        );
    }
}
