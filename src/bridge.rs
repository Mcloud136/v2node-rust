//! Loopback VLESS bridge for the local Xray XHTTP sidecar.
//!
//! Xray terminates XHTTP and re-originates a plain VLESS stream to this
//! listener. The bridge trusts only loopback peers, reuses the normal VLESS
//! user/accounting path, and rejects UDP until XUDP mapping is designed.

use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::Arc,
};

use anyhow::{Context, Result, anyhow, bail};
use arc_swap::ArcSwap;
use tokio::{net::TcpListener, sync::Semaphore, task::JoinHandle};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info};

use crate::{
    panel::NodeInfo,
    vless::{self, VlessContext},
};

pub struct BridgeConfig {
    pub bind: SocketAddr,
    pub connection_limit: Option<Arc<Semaphore>>,
}

impl BridgeConfig {
    pub fn from_node(node: &NodeInfo, connection_limit: Option<Arc<Semaphore>>) -> Result<Self> {
        let settings = node
            .bridge_settings()
            .ok_or_else(|| anyhow!("network_settings.bridge is required for xhttp"))?;
        if settings.port == 0 {
            bail!("network_settings.bridge.port is empty");
        }
        Ok(Self {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), settings.port),
            connection_limit,
        })
    }
}

pub struct BridgeListener {
    #[allow(dead_code)]
    pub local_addr: SocketAddr,
    state: Arc<ArcSwap<Arc<VlessContext>>>,
    join: JoinHandle<()>,
}

impl BridgeListener {
    pub async fn start(
        config: Arc<BridgeConfig>,
        context: Arc<VlessContext>,
        cancel: CancellationToken,
    ) -> Result<Self> {
        let listener = TcpListener::bind(config.bind)
            .await
            .with_context(|| format!("bind xhttp bridge {}", config.bind))?;
        let local_addr = listener.local_addr().context("get xhttp bridge address")?;
        info!(addr = %local_addr, "XHTTP bridge listener started");
        let state = Arc::new(ArcSwap::from_pointee(context));
        let accept_state = state.clone();
        let join = tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = cancel.cancelled() => break,
                    accepted = listener.accept() => {
                        let (stream, peer) = match accepted {
                            Ok(value) => value,
                            Err(error) => {
                                debug!(error = %error, "XHTTP bridge accept failed");
                                continue;
                            }
                        };
                        if !peer.ip().is_loopback() {
                            debug!(peer = %peer, "XHTTP bridge rejected non-loopback peer");
                            continue;
                        }
                        let permit = match config.connection_limit.as_ref() {
                            Some(limit) => match Arc::clone(limit).try_acquire_owned() {
                                Ok(permit) => Some(permit),
                                Err(_) => {
                                    debug!("XHTTP bridge connection limit reached");
                                    continue;
                                }
                            },
                            None => None,
                        };
                        let context = accept_state.load_full();
                        let context = (*context).clone();
                        tokio::spawn(async move {
                            let _permit = permit;
                            if let Err(error) =
                                vless::serve_with_options(stream, None, peer.ip(), context, false, false)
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

    pub fn update(&self, context: Arc<VlessContext>) {
        self.state.store(Arc::new(context));
    }

    pub async fn wait(self) {
        let _ = self.join.await;
    }
}
