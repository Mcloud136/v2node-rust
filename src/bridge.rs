//! Loopback VLESS bridge for the local Xray XHTTP sidecar.
//!
//! Xray terminates XHTTP and re-originates a VLESS stream to this listener.
//! In the default mode the bridge trusts only loopback peers and skips IP
//! device tracking. In fallback mode Xray prepends a PROXY v2 header with the
//! trusted edge client IP, so the normal device/online path is enabled.

use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail};
use arc_swap::ArcSwap;
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    net::TcpListener,
    task::JoinHandle,
    time::timeout,
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use tracing::{debug, info, warn};
use v2node_rust::public_ip::is_public_client_ip;

use v2node_rust::backoff::{AcceptBackoff, LogLimiter};

use crate::{
    limits::ConnectionLimiter,
    panel::NodeInfo,
    vless::{self, VlessContext},
};

const PROXY_V2_SIGNATURE: [u8; 12] = [
    0x0d, 0x0a, 0x0d, 0x0a, 0x00, 0x0d, 0x0a, 0x51, 0x55, 0x49, 0x54, 0x0a,
];
const PROXY_V2_MAX_PAYLOAD: usize = 512;
const PROXY_V2_HEADER_TIMEOUT: Duration = Duration::from_secs(5);

static ACCEPT_LOG: LogLimiter = LogLimiter::new(Duration::from_secs(5));
static LIMIT_LOG: LogLimiter = LogLimiter::new(Duration::from_secs(5));

pub struct BridgeConfig {
    pub bind: SocketAddr,
    pub connection_limit: Option<Arc<ConnectionLimiter>>,
    pub fallback: bool,
    pub tcp_keepalive: Duration,
}

impl BridgeConfig {
    pub fn from_node(
        node: &NodeInfo,
        connection_limit: Option<Arc<ConnectionLimiter>>,
        tcp_keepalive: Duration,
    ) -> Result<Self> {
        let settings = node
            .bridge_settings()
            .ok_or_else(|| anyhow!("network_settings.bridge is required for xhttp"))?;
        if settings.port == 0 {
            bail!("network_settings.bridge.port is empty");
        }
        Ok(Self {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), settings.port),
            connection_limit,
            fallback: settings.fallback,
            tcp_keepalive,
        })
    }
}

/// Listener state swapped atomically on hot config updates.
///
/// The configuration is part of the state (not captured by the accept loop) so
/// runtime fields that affect newly accepted sockets, e.g. `tcp_keepalive` or
/// the connection limiter, apply without rebinding the listener (m5).
struct BridgeState {
    config: Arc<BridgeConfig>,
    context: Arc<VlessContext>,
}

pub struct BridgeListener {
    #[allow(dead_code)]
    pub local_addr: SocketAddr,
    state: Arc<ArcSwap<BridgeState>>,
    join: JoinHandle<()>,
}

impl BridgeListener {
    pub async fn start(
        config: Arc<BridgeConfig>,
        context: Arc<VlessContext>,
        cancel: CancellationToken,
        tracker: TaskTracker,
    ) -> Result<Self> {
        let listener = TcpListener::bind(config.bind)
            .await
            .with_context(|| format!("bind xhttp bridge {}", config.bind))?;
        let local_addr = listener.local_addr().context("get xhttp bridge address")?;
        info!(addr = %local_addr, "XHTTP bridge listener started");
        let state = Arc::new(ArcSwap::from_pointee(BridgeState { config, context }));
        let accept_state = state.clone();
        let join = tokio::spawn(async move {
            let mut backoff = AcceptBackoff::new();
            loop {
                tokio::select! {
                    () = cancel.cancelled() => break,
                    accepted = listener.accept() => {
                        let (stream, peer) = match accepted {
                            Ok(value) => {
                                backoff.reset();
                                value
                            }
                            Err(error) => {
                                // Mirror the WS listener: transient accept errors
                                // (EMFILE, ECONNABORTED) must not busy-loop.
                                if let Some(suppressed) = ACCEPT_LOG.allow() {
                                    warn!(
                                        error = %error,
                                        suppressed,
                                        "XHTTP bridge accept failed; retrying with backoff"
                                    );
                                }
                                tokio::time::sleep(backoff.next_delay()).await;
                                continue;
                            }
                        };
                        if !peer.ip().is_loopback() {
                            debug!(peer = %peer, "XHTTP bridge rejected non-loopback peer");
                            continue;
                        }
                        // Load the live configuration for every accept: hot
                        // updates of keepalive / limiter / fallback apply to new
                        // sockets without a rebind (m5).
                        let current = accept_state.load_full();
                        let config = Arc::clone(&current.config);
                        let context = Arc::clone(&current.context);
                        if !config.tcp_keepalive.is_zero()
                            && let Err(error) =
                                v2node_rust::net::apply_tcp_keepalive(&stream, config.tcp_keepalive)
                        {
                            debug!(peer = %peer, error = %error, "tcp keepalive partially applied");
                        }
                        let permit = match config.connection_limit.as_ref() {
                            Some(limit) => match limit.try_acquire() {
                                Some(permit) => Some(permit),
                                None => {
                                    if let Some(suppressed) = LIMIT_LOG.allow() {
                                        debug!(
                                            active = limit.active(),
                                            max = limit.max(),
                                            suppressed,
                                            "XHTTP bridge connection limit reached"
                                        );
                                    }
                                    continue;
                                }
                            },
                            None => None,
                        };
                        let fallback = config.fallback;
                        tracker.spawn(async move {
                            let _permit = permit;
                            let mut stream = stream;
                            stream.set_nodelay(true).ok();
                            let (client_ip, report_online) = if fallback {
                                match read_proxy_v2(&mut stream).await {
                                    Ok(ip) if is_public_client_ip(ip) => (ip, true),
                                    Ok(ip) => {
                                        debug!(ip = %ip, "XHTTP bridge rejected untrusted PROXY source");
                                        return;
                                    }
                                    Err(error) => {
                                        debug!(%error, "XHTTP bridge rejected invalid PROXY header");
                                        return;
                                    }
                                }
                            } else {
                                (peer.ip(), false)
                            };
                            if let Err(error) = vless::serve_with_options(
                                stream,
                                None,
                                client_ip,
                                context,
                                false,
                                report_online,
                            )
                            .await
                            {
                                debug!(peer = %peer, error = %error, "XHTTP bridge session ended");
                            }
                        });
                    }
                }
            }
        });
        Ok(Self {
            local_addr,
            state,
            join,
        })
    }

    pub fn update(&self, config: Arc<BridgeConfig>, context: Arc<VlessContext>) {
        self.state.store(Arc::new(BridgeState { config, context }));
    }

    pub async fn wait(self) {
        let _ = self.join.await;
    }
}

async fn read_proxy_v2<R>(reader: &mut R) -> Result<IpAddr>
where
    R: AsyncRead + Unpin,
{
    let mut header = [0u8; 16];
    timeout(PROXY_V2_HEADER_TIMEOUT, reader.read_exact(&mut header))
        .await
        .map_err(|_| anyhow!("PROXY v2 header timeout"))?
        .context("read PROXY v2 header")?;
    if header[..12] != PROXY_V2_SIGNATURE {
        bail!("invalid PROXY v2 signature");
    }
    let version_command = header[12];
    if version_command >> 4 != 2 {
        bail!("invalid PROXY v2 version");
    }
    if version_command & 0x0f != 1 {
        bail!("PROXY v2 command {} is not PROXY", version_command & 0x0f);
    }
    let family_protocol = header[13];
    if family_protocol & 0x0f != 1 {
        bail!("PROXY v2 transport is not STREAM");
    }
    let length = u16::from_be_bytes([header[14], header[15]]) as usize;
    if length > PROXY_V2_MAX_PAYLOAD {
        bail!("PROXY v2 payload too large: {length}");
    }
    let mut payload = [0u8; PROXY_V2_MAX_PAYLOAD];
    timeout(
        PROXY_V2_HEADER_TIMEOUT,
        reader.read_exact(&mut payload[..length]),
    )
    .await
    .map_err(|_| anyhow!("PROXY v2 payload timeout"))?
    .context("read PROXY v2 payload")?;
    match family_protocol >> 4 {
        1 if length >= 12 => Ok(IpAddr::V4(Ipv4Addr::new(
            payload[0], payload[1], payload[2], payload[3],
        ))),
        2 if length >= 36 => {
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&payload[..16]);
            Ok(IpAddr::V6(Ipv6Addr::from(octets)))
        }
        family => bail!("unsupported PROXY v2 address family {family}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncWriteExt, duplex};

    fn proxy_v4(src: [u8; 4], dst: [u8; 4], sport: u16, dport: u16) -> Vec<u8> {
        let mut buffer = Vec::new();
        buffer.extend_from_slice(&PROXY_V2_SIGNATURE);
        buffer.push(0x21);
        buffer.push(0x11);
        buffer.extend_from_slice(&12u16.to_be_bytes());
        buffer.extend_from_slice(&src);
        buffer.extend_from_slice(&dst);
        buffer.extend_from_slice(&sport.to_be_bytes());
        buffer.extend_from_slice(&dport.to_be_bytes());
        buffer
    }

    fn proxy_v6(src: [u8; 16], dst: [u8; 16], sport: u16, dport: u16) -> Vec<u8> {
        let mut buffer = Vec::new();
        buffer.extend_from_slice(&PROXY_V2_SIGNATURE);
        buffer.push(0x21);
        buffer.push(0x21);
        buffer.extend_from_slice(&36u16.to_be_bytes());
        buffer.extend_from_slice(&src);
        buffer.extend_from_slice(&dst);
        buffer.extend_from_slice(&sport.to_be_bytes());
        buffer.extend_from_slice(&dport.to_be_bytes());
        buffer
    }

    #[tokio::test]
    async fn reads_proxy_v2_ipv4_and_preserves_payload() {
        let (mut client, mut server) = duplex(256);
        let mut bytes = proxy_v4([203, 0, 113, 7], [127, 0, 0, 1], 0, 8443);
        bytes.extend_from_slice(b"VLESS");
        let writer = tokio::spawn(async move {
            client.write_all(&bytes).await.unwrap();
        });

        let ip = read_proxy_v2(&mut server).await.unwrap();
        assert_eq!(ip, "203.0.113.7".parse::<IpAddr>().unwrap());
        let mut payload = [0u8; 5];
        server.read_exact(&mut payload).await.unwrap();
        assert_eq!(&payload, b"VLESS");
        writer.await.unwrap();
    }

    #[tokio::test]
    async fn rejects_invalid_proxy_signature() {
        let (mut client, mut server) = duplex(256);
        let mut bytes = proxy_v4([203, 0, 113, 7], [127, 0, 0, 1], 0, 8443);
        bytes[0] = 0;
        client.write_all(&bytes).await.unwrap();
        assert!(read_proxy_v2(&mut server).await.is_err());
    }

    #[tokio::test]
    async fn reads_proxy_v2_ipv6() {
        let (mut client, mut server) = duplex(256);
        let mut source = [0u8; 16];
        source[0] = 0x20;
        source[1] = 0x01;
        source[2] = 0x0d;
        source[3] = 0xb8;
        source[15] = 7;
        let mut destination = [0u8; 16];
        destination[15] = 1;
        client
            .write_all(&proxy_v6(source, destination, 0, 8443))
            .await
            .unwrap();
        let ip = read_proxy_v2(&mut server).await.unwrap();
        assert_eq!(ip, "2001:db8::7".parse::<IpAddr>().unwrap());
    }

    #[tokio::test]
    async fn rejects_local_proxy_command() {
        let (mut client, mut server) = duplex(256);
        let mut bytes = proxy_v4([203, 0, 113, 7], [127, 0, 0, 1], 0, 8443);
        bytes[12] = 0x20;
        client.write_all(&bytes).await.unwrap();
        assert!(read_proxy_v2(&mut server).await.is_err());
    }

    fn test_context() -> Arc<VlessContext> {
        Arc::new(VlessContext {
            state: Arc::new(crate::state::NodeState::new()),
            runtime: Arc::new(crate::config::RuntimeConfig::default()),
            node: Arc::new(crate::panel::NodeInfo::default()),
            encryption: None,
            cancel: CancellationToken::new(),
            dns: Default::default(),
        })
    }

    #[tokio::test]
    async fn hot_update_swaps_config_without_rebinding() {
        let config = Arc::new(BridgeConfig {
            bind: "127.0.0.1:0".parse().unwrap(),
            connection_limit: Some(Arc::new(ConnectionLimiter::new(2))),
            fallback: false,
            tcp_keepalive: Duration::ZERO,
        });
        let limiter = config.connection_limit.clone().unwrap();
        let cancel = CancellationToken::new();
        let listener =
            BridgeListener::start(config, test_context(), cancel.clone(), TaskTracker::new())
                .await
                .unwrap();
        let bound_addr = listener.local_addr;
        assert_eq!(listener.state.load().config.tcp_keepalive, Duration::ZERO);

        let updated = Arc::new(BridgeConfig {
            bind: bound_addr,
            connection_limit: Some(limiter.clone()),
            fallback: false,
            tcp_keepalive: Duration::from_secs(30),
        });
        listener.update(updated, test_context());
        let current = listener.state.load_full();
        assert_eq!(
            current.config.tcp_keepalive,
            Duration::from_secs(30),
            "runtime fields must apply to future accepts"
        );
        assert!(
            Arc::ptr_eq(current.config.connection_limit.as_ref().unwrap(), &limiter),
            "the limiter object must be shared, so no rebind is needed"
        );
        // The socket itself was never rebound.
        assert_eq!(listener.local_addr, bound_addr);
        cancel.cancel();
        listener.wait().await;
    }

    #[test]
    fn rejects_non_public_client_ips() {
        assert!(!is_public_client_ip("127.0.0.1".parse().unwrap()));
        assert!(!is_public_client_ip("::1".parse().unwrap()));
        assert!(!is_public_client_ip("0.0.0.0".parse().unwrap()));
        assert!(!is_public_client_ip("::ffff:127.0.0.1".parse().unwrap()));
        assert!(!is_public_client_ip("10.0.0.1".parse().unwrap()));
        assert!(is_public_client_ip("203.0.113.7".parse().unwrap()));
        assert!(is_public_client_ip("2001:db8::1".parse().unwrap()));
    }
}
