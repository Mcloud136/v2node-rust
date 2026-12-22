//! Loopback HTTP/2 metadata gateway for the XHTTP sidecar.
//!
//! Cloudflare overwrites `CF-Connecting-IP` with the real client address but
//! does not allow Transform Rules to rewrite `X-Forwarded-For`. This gateway
//! terminates the loopback origin TLS/H2 hop, strips any client-supplied
//! forwarding headers, and forwards a sanitized `X-Forwarded-For` to Xray.

use std::{
    error::Error,
    io::ErrorKind,
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail};
use bytes::Bytes;
use clap::Parser;
use http::{HeaderMap, HeaderName, HeaderValue, Request, Response, StatusCode, Uri, header};
use http_body_util::{BodyExt, combinators::BoxBody};
use hyper::{body::Incoming, server::conn::http2, service::service_fn};
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::{TokioExecutor, TokioIo},
};
use rustls::ServerConfig;
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tracing::{debug, info, warn};
use v2node_rust::backoff::{AcceptBackoff, LogLimiter};
use v2node_rust::public_ip::is_public_client_ip;

type BoxError = Box<dyn Error + Send + Sync>;
type ProxyBody = BoxBody<Bytes, BoxError>;

/// Bound the TLS handshake so half-open clients cannot pin an fd forever.
const TLS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
static ACCEPT_LOG: LogLimiter = LogLimiter::new(Duration::from_secs(5));
static TLS_TIMEOUT_LOG: LogLimiter = LogLimiter::new(Duration::from_secs(5));

#[derive(Debug, Parser)]
#[command(about = "Loopback HTTP/2 gateway that sanitizes X-Forwarded-For")]
struct Args {
    /// Address to listen on (must be loopback).
    #[arg(long, default_value = "127.0.0.1:10003")]
    listen: SocketAddr,
    /// Xray XHTTP HTTP/2 (h2c) authority, for example 127.0.0.1:10002.
    #[arg(long, default_value = "127.0.0.1:10002")]
    upstream: String,
    /// TLS certificate presented to cloudflared.
    #[arg(long)]
    cert: PathBuf,
    /// TLS private key presented to cloudflared.
    #[arg(long)]
    key: PathBuf,
    /// Header name Xray uses as its trusted-XFF marker.
    #[arg(long, conflicts_with = "marker_file")]
    marker: Option<String>,
    /// File containing the trusted-XFF marker header name (recommended; 0600).
    #[arg(long)]
    marker_file: Option<PathBuf>,
}

const DEFAULT_MARKER: &str = "X-Wxmuma-Edge-Trusted";

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let args = Args::parse();
    if !args.listen.ip().is_loopback() {
        bail!("gateway listen address must be loopback");
    }
    let upstream: http::uri::Authority = args
        .upstream
        .parse()
        .with_context(|| format!("invalid upstream authority {:?}", args.upstream))?;
    if !is_loopback_authority(&upstream) {
        bail!("gateway upstream must be loopback: {upstream}");
    }
    let default_marker = args.marker.is_none() && args.marker_file.is_none();
    let marker = load_marker(args.marker, args.marker_file)?;
    if default_marker {
        warn!("using the default XHTTP marker; configure --marker-file in production");
    }
    if is_reserved_marker(&marker) {
        bail!("gateway marker must not be a reserved or forwarding header: {marker}");
    }
    let tls = Arc::new(load_tls(&args.cert, &args.key)?);
    let acceptor = TlsAcceptor::from(tls);
    let listener = TcpListener::bind(args.listen)
        .await
        .with_context(|| format!("bind gateway {}", args.listen))?;
    info!(listen = %args.listen, upstream = %upstream, "XHTTP metadata gateway started");

    let mut connector = HttpConnector::new();
    connector.enforce_http(false);
    connector.set_connect_timeout(Some(Duration::from_secs(5)));
    connector.set_nodelay(true);
    let client: Client<HttpConnector, ProxyBody> = Client::builder(TokioExecutor::new())
        .http2_only(true)
        .http2_adaptive_window(true)
        .build(connector);
    let upstream = Arc::new(upstream);

    let mut backoff = AcceptBackoff::new();
    loop {
        let (stream, peer) = match listener.accept().await {
            Ok(value) => {
                backoff.reset();
                value
            }
            Err(error) => {
                // Never exit the gateway on a transient accept error.
                if let Some(suppressed) = ACCEPT_LOG.allow() {
                    warn!(
                        error = %error,
                        suppressed,
                        "gateway accept failed; retrying with backoff"
                    );
                }
                tokio::time::sleep(backoff.next_delay()).await;
                continue;
            }
        };
        if !peer.ip().is_loopback() {
            continue;
        }
        let acceptor = acceptor.clone();
        let client = client.clone();
        let upstream = upstream.clone();
        let marker = marker.clone();
        let _ = stream.set_nodelay(true);
        tokio::spawn(async move {
            let tls_stream =
                match tokio::time::timeout(TLS_HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await {
                    Ok(Ok(stream)) => stream,
                    Ok(Err(error)) => {
                        log_tls_error(peer, &error);
                        return;
                    }
                    Err(_) => {
                        // Half-open clients can time out in bulk; keep the
                        // warning but rate-limit it (m6).
                        if let Some(suppressed) = TLS_TIMEOUT_LOG.allow() {
                            warn!(
                                peer = %peer,
                                suppressed,
                                "gateway TLS handshake timeout"
                            );
                        }
                        return;
                    }
                };
            let service = service_fn(move |request| {
                handle(request, client.clone(), upstream.clone(), marker.clone())
            });
            if let Err(error) = http2::Builder::new(TokioExecutor::new())
                .adaptive_window(true)
                .serve_connection(TokioIo::new(tls_stream), service)
                .await
            {
                warn!(peer = %peer, %error, "gateway HTTP/2 connection ended");
            }
        });
    }
}

async fn handle(
    request: Request<Incoming>,
    client: Client<HttpConnector, ProxyBody>,
    upstream: Arc<http::uri::Authority>,
    marker: HeaderName,
) -> Result<Response<ProxyBody>, std::convert::Infallible> {
    match proxy(request, client, upstream, marker).await {
        Ok(response) => Ok(response),
        Err(error) => {
            warn!(%error, "gateway proxy request failed");
            Ok(error_response(StatusCode::BAD_GATEWAY))
        }
    }
}

async fn proxy(
    request: Request<Incoming>,
    client: Client<HttpConnector, ProxyBody>,
    upstream: Arc<http::uri::Authority>,
    marker: HeaderName,
) -> Result<Response<ProxyBody>> {
    let (mut parts, body) = request.into_parts();
    let client_ip = parts
        .headers
        .get("cf-connecting-ip")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<IpAddr>().ok())
        .filter(|ip| is_public_client_ip(*ip))
        .ok_or_else(|| anyhow!("missing or invalid CF-Connecting-IP"))?;

    sanitize_headers(&mut parts.headers, marker, client_ip)?;
    let path = parts
        .uri
        .path_and_query()
        .map(|value| value.as_str())
        .unwrap_or("/");
    let uri = Uri::builder()
        .scheme("http")
        .authority(upstream.as_ref().clone())
        .path_and_query(path)
        .build()
        .context("build upstream URI")?;
    let mut upstream_request = Request::builder()
        .method(parts.method)
        .uri(uri)
        .body(box_body(body))
        .context("build upstream request")?;
    *upstream_request.headers_mut() = parts.headers;
    let response = client
        .request(upstream_request)
        .await
        .context("upstream XHTTP request")?;
    let (mut parts, body) = response.into_parts();
    retain_end_to_end(&mut parts.headers);
    let mut downstream = Response::builder()
        .status(parts.status)
        .body(box_body(body))
        .context("build downstream response")?;
    *downstream.headers_mut() = parts.headers;
    Ok(downstream)
}

fn sanitize_headers(headers: &mut HeaderMap, marker: HeaderName, client_ip: IpAddr) -> Result<()> {
    drop(headers.remove(header::HOST));
    remove_hop_by_hop(headers);
    for name in FORWARDING_HEADERS {
        drop(headers.remove(name));
    }
    headers.insert(
        HeaderName::from_static("x-forwarded-for"),
        HeaderValue::from_str(&client_ip.to_string()).context("encode client IP")?,
    );
    headers.insert(marker, HeaderValue::from_static("1"));
    Ok(())
}

fn retain_end_to_end(headers: &mut HeaderMap) {
    remove_hop_by_hop(headers);
}

fn remove_hop_by_hop(headers: &mut HeaderMap) {
    for name in HOP_BY_HOP_HEADERS {
        drop(headers.remove(name));
    }
}

fn load_marker(marker: Option<String>, marker_file: Option<PathBuf>) -> Result<HeaderName> {
    let value = match (marker, marker_file) {
        (Some(value), None) => value,
        (None, Some(path)) => std::fs::read_to_string(&path)
            .with_context(|| format!("read marker file {}", path.display()))?,
        (None, None) => DEFAULT_MARKER.to_string(),
        (Some(_), Some(_)) => bail!("--marker and --marker-file are mutually exclusive"),
    };
    let value = value.trim();
    if value.is_empty() {
        bail!("marker must not be empty");
    }
    HeaderName::from_bytes(value.as_bytes()).with_context(|| "invalid marker header")
}

const FORWARDING_HEADERS: [&str; 6] = [
    "cf-connecting-ip",
    "x-forwarded-for",
    "forwarded",
    "x-real-ip",
    "true-client-ip",
    "x-client-ip",
];

fn is_forwarding_header(name: &HeaderName) -> bool {
    FORWARDING_HEADERS.contains(&name.as_str())
}

fn is_reserved_marker(name: &HeaderName) -> bool {
    name == header::HOST || is_hop_by_hop(name) || is_forwarding_header(name)
}

fn is_loopback_authority(authority: &http::uri::Authority) -> bool {
    let host = authority.host();
    let host = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host);
    host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

fn log_tls_error(peer: SocketAddr, error: &std::io::Error) {
    if matches!(
        error.kind(),
        ErrorKind::UnexpectedEof
            | ErrorKind::ConnectionReset
            | ErrorKind::ConnectionAborted
            | ErrorKind::BrokenPipe
    ) {
        debug!(peer = %peer, %error, "gateway TLS handshake closed");
    } else {
        warn!(peer = %peer, %error, "gateway TLS handshake failed");
    }
}

const HOP_BY_HOP_HEADERS: [&str; 8] = [
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

fn is_hop_by_hop(name: &HeaderName) -> bool {
    HOP_BY_HOP_HEADERS.contains(&name.as_str())
}

fn box_body<B>(body: B) -> ProxyBody
where
    B: http_body::Body<Data = Bytes> + Send + Sync + 'static,
    B::Error: Error + Send + Sync + 'static,
{
    body.map_err(|error| Box::new(error) as BoxError).boxed()
}

fn error_response(status: StatusCode) -> Response<ProxyBody> {
    let body = box_body(http_body_util::Full::new(Bytes::new()));
    Response::builder()
        .status(status)
        .body(body)
        .unwrap_or_else(|_| Response::new(box_body(http_body_util::Full::new(Bytes::new()))))
}

fn load_tls(cert_path: &PathBuf, key_path: &PathBuf) -> Result<ServerConfig> {
    let cert_file =
        std::fs::File::open(cert_path).with_context(|| format!("open {}", cert_path.display()))?;
    let key_file =
        std::fs::File::open(key_path).with_context(|| format!("open {}", key_path.display()))?;
    let certs = rustls_pemfile::certs(&mut std::io::BufReader::new(cert_file))
        .collect::<std::result::Result<Vec<_>, _>>()
        .context("parse TLS certificate")?;
    if certs.is_empty() {
        bail!("TLS certificate file contains no certificates");
    }
    let key = rustls_pemfile::private_key(&mut std::io::BufReader::new(key_file))
        .context("parse TLS private key")?
        .ok_or_else(|| anyhow!("TLS private key file contains no key"))?;
    // Prefer ChaCha20-Poly1305 only when the host lacks AES-NI (e.g. the QEMU
    // srv85 node): software AES-GCM is ~5x slower per byte there and the
    // gateway TLS hop becomes the throughput bottleneck. On AES-NI hosts keep
    // rustls' default order. If the client does not offer ChaCha20, rustls
    // still falls back to AES-GCM.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let mut provider = rustls::crypto::aws_lc_rs::default_provider();
    if !host_has_aes_ni() {
        let mut suites = provider.cipher_suites.clone();
        suites.sort_by_key(|suite| {
            let is_chacha = matches!(
                suite.suite(),
                rustls::CipherSuite::TLS13_CHACHA20_POLY1305_SHA256
                    | rustls::CipherSuite::TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256
                    | rustls::CipherSuite::TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256
            );
            if is_chacha { 0 } else { 1 }
        });
        provider.cipher_suites = suites;
    }
    let default_provider = Arc::new(provider);
    let mut config = ServerConfig::builder_with_provider(default_provider)
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
        .context("build TLS protocol versions")?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .context("build TLS server config")?;
    config.ignore_client_order = !host_has_aes_ni();
    config.alpn_protocols = vec![b"h2".to_vec()];
    Ok(config)
}

/// Whether the local CPU advertises AES-NI (`aes` in `/proc/cpuinfo` flags on
/// x86_64; always true on other architectures where rustls uses its own path).
fn host_has_aes_ni() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        std::fs::read_to_string("/proc/cpuinfo")
            .map(|text| {
                text.lines()
                    .filter(|line| line.starts_with("flags"))
                    .any(|line| {
                        line.split(|c: char| c.is_whitespace() || c == ':')
                            .any(|token| token == "aes")
                    })
            })
            .unwrap_or(true)
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitized_headers_keep_only_trusted_forwarding() {
        let mut source = HeaderMap::new();
        source.insert(
            HeaderName::from_static("x-forwarded-for"),
            HeaderValue::from_static("198.51.100.9"),
        );
        source.insert(
            HeaderName::from_static("cf-connecting-ip"),
            HeaderValue::from_static("198.51.100.9"),
        );
        source.insert(
            HeaderName::from_static("forwarded"),
            HeaderValue::from_static("for=198.51.100.9"),
        );
        source.insert(
            HeaderName::from_static("x-real-ip"),
            HeaderValue::from_static("198.51.100.9"),
        );
        source.insert(
            HeaderName::from_static("true-client-ip"),
            HeaderValue::from_static("198.51.100.9"),
        );
        source.insert(
            HeaderName::from_static("x-client-ip"),
            HeaderValue::from_static("198.51.100.9"),
        );
        source.insert(
            HeaderName::from_static("host"),
            HeaderValue::from_static("example.test"),
        );
        source.insert(
            HeaderName::from_static("x-test"),
            HeaderValue::from_static("keep"),
        );
        for name in HOP_BY_HOP_HEADERS {
            source.insert(
                HeaderName::from_bytes(name.as_bytes()).expect("hop name"),
                HeaderValue::from_static("strip"),
            );
        }
        let marker = HeaderName::from_static("x-wxmuma-edge-trusted");
        let mut headers = source;
        sanitize_headers(
            &mut headers,
            marker.clone(),
            "203.0.113.10".parse().expect("test ip"),
        )
        .expect("sanitize");

        assert_eq!(headers.get("x-forwarded-for").expect("xff"), "203.0.113.10");
        assert_eq!(headers.get(marker).expect("marker"), "1");
        assert_eq!(headers.get("x-test").expect("pass-through"), "keep");
        for name in [
            "cf-connecting-ip",
            "forwarded",
            "x-real-ip",
            "true-client-ip",
            "x-client-ip",
            "host",
        ] {
            assert!(headers.get(name).is_none(), "{name} must be stripped");
        }
        for name in HOP_BY_HOP_HEADERS {
            assert!(headers.get(name).is_none(), "{name} must be stripped");
        }
    }

    #[test]
    fn reserved_markers_are_rejected() {
        for name in [
            "host",
            "x-forwarded-for",
            "cf-connecting-ip",
            "forwarded",
            "x-real-ip",
            "connection",
        ] {
            assert!(
                is_reserved_marker(&HeaderName::from_bytes(name.as_bytes()).expect("name")),
                "{name}"
            );
        }
        assert!(!is_reserved_marker(&HeaderName::from_static(
            "x-wxmuma-edge-trusted"
        )));
    }

    #[test]
    fn marker_comes_from_argument_file_or_default() {
        let default = load_marker(None, None).expect("default marker");
        assert_eq!(default.as_str(), DEFAULT_MARKER.to_ascii_lowercase());

        let argument =
            load_marker(Some("X-Test-Marker".to_string()), None).expect("argument marker");
        assert_eq!(argument.as_str(), "x-test-marker");

        let path = std::env::temp_dir().join(format!(
            "v2node-marker-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::write(&path, "X-File-Marker\n").expect("write marker");
        let file = load_marker(None, Some(path.clone())).expect("file marker");
        std::fs::remove_file(path).expect("remove marker");
        assert_eq!(file.as_str(), "x-file-marker");
    }

    #[test]
    fn marker_rejects_empty_and_conflicting_inputs() {
        assert!(load_marker(Some("  \n".to_string()), None).is_err());
        assert!(load_marker(Some("X-Test".to_string()), Some(PathBuf::from("unused"))).is_err());
    }

    #[test]
    fn upstream_must_be_literal_loopback() {
        for value in ["127.0.0.1:10002", "[::1]:10002", "127.5.5.5:10002"] {
            let authority: http::uri::Authority = value.parse().expect("authority");
            assert!(is_loopback_authority(&authority), "{value}");
        }
        for value in ["10.0.0.1:10002", "[2001:db8::1]:10002", "example.com:10002"] {
            let authority: http::uri::Authority = value.parse().expect("authority");
            assert!(!is_loopback_authority(&authority), "{value}");
        }
    }
}
