//! WebSocket Upgrade capability-token encoding, validation, and replay protection.

use anyhow::{Context, Result, anyhow, bail};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use hmac::{Hmac, KeyInit, Mac};
use http::HeaderName;
use parking_lot::Mutex;
use serde::Deserialize;
use sha2::Sha256;
use std::{
    collections::{BTreeMap, HashMap},
    fmt,
    net::IpAddr,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const TOKEN_VERSION: u8 = 1;
const MAC_DOMAIN: &[u8] = b"wxmuma-capability/v1\0";
const DEFAULT_HEADER: &str = "X-Wxmuma-Capability";
const DEFAULT_MAX_TTL_SEC: u64 = 300;
const DEFAULT_CLOCK_SKEW_SEC: u64 = 120;
const MAX_CONFIGURED_TTL_SEC: u64 = 86_400;
const MAX_KID_BYTES: usize = 64;
const SECRET_BYTES: usize = 32;
const NONCE_BYTES: usize = 16;
const WEBSOCKET_KEY_BYTES: usize = 16;

/// Default upper bound for the in-process nonce replay table.
pub const DEFAULT_NONCE_CAPACITY: usize = 65_536;

/// Capability-token enforcement mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CapabilityMode {
    /// Disable capability validation and preserve legacy behavior.
    #[default]
    Off,
    /// Allow requests without a token, but validate every supplied token.
    Optional,
    /// Require a valid token before accepting the WebSocket upgrade.
    Required,
}

/// A configured HMAC key. The secret is Base64URL without padding.
/// A configured HMAC key. The secret is Base64URL without padding.
#[derive(Clone, Deserialize)]
pub struct CapabilityKey {
    /// Stable key identifier carried in the token payload.
    pub kid: String,
    /// Base64URL-encoded 32-byte HMAC secret.
    pub secret: String,
}

impl fmt::Debug for CapabilityKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CapabilityKey")
            .field("kid", &self.kid)
            .field("secret", &"<redacted>")
            .finish()
    }
}

/// Capability-token settings embedded in `network_settings`.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct CapabilitySettings {
    /// Enforcement mode; defaults to `off`.
    pub mode: CapabilityMode,
    /// HTTP header carrying the token.
    pub header: String,
    /// Maximum accepted token lifetime in seconds.
    pub max_ttl_sec: u64,
    /// Allowed clock skew in seconds in either direction.
    pub clock_skew_sec: u64,
    /// Owner node ID bound into tokens; defaults to the configured node ID when absent.
    pub node_id: Option<u32>,
    /// Preferred signing and verification key.
    pub current: Option<CapabilityKey>,
    /// Previous key accepted during the rotation overlap.
    pub previous: Option<CapabilityKey>,
}

impl Default for CapabilitySettings {
    fn default() -> Self {
        Self {
            mode: CapabilityMode::Off,
            header: DEFAULT_HEADER.to_owned(),
            max_ttl_sec: DEFAULT_MAX_TTL_SEC,
            clock_skew_sec: DEFAULT_CLOCK_SKEW_SEC,
            node_id: None,
            current: None,
            previous: None,
        }
    }
}

impl CapabilitySettings {
    /// Validate all capability settings, including key identifiers and secrets.
    pub fn validate(&self) -> Result<()> {
        HeaderName::from_bytes(self.header.as_bytes())
            .map_err(|_| anyhow!("invalid capability header name"))?;
        let header = self.header.to_ascii_lowercase();
        if matches!(
            header.as_str(),
            "host"
                | "connection"
                | "upgrade"
                | "sec-websocket-key"
                | "sec-websocket-accept"
                | "sec-websocket-version"
                | "sec-websocket-protocol"
                | "content-length"
                | "transfer-encoding"
        ) {
            bail!("capability header conflicts with WebSocket or HTTP semantics");
        }
        if self.max_ttl_sec == 0 || self.max_ttl_sec > MAX_CONFIGURED_TTL_SEC {
            bail!("capability max_ttl_sec must be between 1 and 86400");
        }
        if self.clock_skew_sec > MAX_CONFIGURED_TTL_SEC {
            bail!("capability clock_skew_sec must be between 0 and 86400");
        }
        if self.node_id == Some(0) {
            bail!("capability node_id must be greater than zero");
        }
        if self.mode != CapabilityMode::Off {
            let current = self
                .current
                .as_ref()
                .ok_or_else(|| anyhow!("capability mode requires current key"))?;
            validate_key(current)?;
        } else if let Some(current) = &self.current {
            validate_key(current)?;
        }
        if let Some(previous) = &self.previous {
            validate_key(previous)?;
        }
        if let (Some(current), Some(previous)) = (&self.current, &self.previous)
            && current.kid == previous.kid
        {
            bail!("capability current and previous kid must differ");
        }
        Ok(())
    }
}

fn validate_key(key: &CapabilityKey) -> Result<()> {
    validate_bounded_text("capability kid", &key.kid, 1, MAX_KID_BYTES)?;
    let secret = decode_base64url(&key.secret).context("decode capability secret")?;
    if secret.len() != SECRET_BYTES {
        bail!("capability secret must decode to exactly 32 bytes");
    }
    Ok(())
}

#[derive(Clone)]
struct Key {
    kid: String,
    secret: [u8; SECRET_BYTES],
}

impl fmt::Debug for Key {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Key")
            .field("kid", &self.kid)
            .field("secret", &"<redacted>")
            .finish()
    }
}

impl TryFrom<&CapabilityKey> for Key {
    type Error = anyhow::Error;

    fn try_from(value: &CapabilityKey) -> Result<Self> {
        let decoded = decode_base64url(&value.secret).context("decode capability secret")?;
        let secret: [u8; SECRET_BYTES] = decoded
            .try_into()
            .map_err(|_| anyhow!("capability secret must decode to exactly 32 bytes"))?;
        Ok(Self {
            kid: value.kid.clone(),
            secret,
        })
    }
}

/// Request fields bound by a capability token.
#[derive(Debug, Clone, Copy)]
pub struct CapabilityRequest<'a> {
    /// Raw Host header value.
    pub host: &'a str,
    /// Raw origin-form request target, including the query string.
    pub raw_request_target: &'a str,
    /// Raw `Sec-WebSocket-Key` header value.
    pub sec_websocket_key: &'a str,
    /// Whether `Sec-WebSocket-Protocol` was present.
    pub has_early_data: bool,
}

/// Stable, non-sensitive rejection reasons for logs and metrics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapabilityRejectReason {
    /// A required token header was absent.
    Missing,
    /// More than one token header was supplied.
    Duplicate,
    /// The token exceeded the configured header-size budget.
    TooLarge,
    /// The token or payload encoding was malformed.
    Malformed,
    /// The payload referenced an unknown key identifier.
    UnknownKey,
    /// A request-binding field did not match the token.
    BindingMismatch,
    /// The token was outside its accepted time window.
    TimeWindow,
    /// HMAC verification failed.
    Authentication,
    /// The nonce had already been consumed.
    Replay,
    /// The bounded nonce table was full.
    Capacity,
    /// Required mode rejected a request carrying early data.
    EarlyData,
}

impl CapabilityRejectReason {
    /// Return a stable snake_case metric/log label.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::Duplicate => "duplicate",
            Self::TooLarge => "too_large",
            Self::Malformed => "malformed",
            Self::UnknownKey => "unknown_key",
            Self::BindingMismatch => "binding_mismatch",
            Self::TimeWindow => "time_window",
            Self::Authentication => "authentication",
            Self::Replay => "replay",
            Self::Capacity => "capacity",
            Self::EarlyData => "early_data",
        }
    }
}

impl fmt::Display for CapabilityRejectReason {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

const REJECT_REASONS: [CapabilityRejectReason; 11] = [
    CapabilityRejectReason::Missing,
    CapabilityRejectReason::Duplicate,
    CapabilityRejectReason::TooLarge,
    CapabilityRejectReason::Malformed,
    CapabilityRejectReason::UnknownKey,
    CapabilityRejectReason::BindingMismatch,
    CapabilityRejectReason::TimeWindow,
    CapabilityRejectReason::Authentication,
    CapabilityRejectReason::Replay,
    CapabilityRejectReason::Capacity,
    CapabilityRejectReason::EarlyData,
];

/// Non-sensitive capability counters. Labels are fixed enums, never request data.
#[derive(Debug, Default)]
pub struct CapabilityMetrics {
    requests_total: AtomicU64,
    token_present_total: AtomicU64,
    token_valid_total: AtomicU64,
    accepted_total: AtomicU64,
    rejected_total: AtomicU64,
    rejections: [AtomicU64; REJECT_REASONS.len()],
    validation_duration_nanos_total: AtomicU64,
    nonce_store_entries: AtomicU64,
    nonce_store_capacity: AtomicU64,
}

impl CapabilityMetrics {
    fn record(
        &self,
        token_present: bool,
        result: Result<(), CapabilityRejectReason>,
        elapsed: Duration,
    ) {
        self.requests_total.fetch_add(1, Ordering::Relaxed);
        if token_present {
            self.token_present_total.fetch_add(1, Ordering::Relaxed);
        }
        self.validation_duration_nanos_total.fetch_add(
            elapsed.as_nanos().min(u128::from(u64::MAX)) as u64,
            Ordering::Relaxed,
        );
        match result {
            Ok(()) => {
                self.accepted_total.fetch_add(1, Ordering::Relaxed);
                if token_present {
                    self.token_valid_total.fetch_add(1, Ordering::Relaxed);
                }
            }
            Err(reason) => {
                self.rejected_total.fetch_add(1, Ordering::Relaxed);
                let index = REJECT_REASONS
                    .iter()
                    .position(|candidate| *candidate == reason)
                    .unwrap_or_default();
                self.rejections[index].fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    fn set_nonce_usage(&self, entries: usize, capacity: usize) {
        self.nonce_store_entries
            .store(entries as u64, Ordering::Relaxed);
        self.nonce_store_capacity
            .store(capacity as u64, Ordering::Relaxed);
    }

    /// Take a point-in-time snapshot suitable for logs or a future metrics exporter.
    #[must_use]
    pub fn snapshot(&self) -> CapabilityMetricsSnapshot {
        CapabilityMetricsSnapshot {
            requests_total: self.requests_total.load(Ordering::Relaxed),
            token_present_total: self.token_present_total.load(Ordering::Relaxed),
            token_valid_total: self.token_valid_total.load(Ordering::Relaxed),
            accepted_total: self.accepted_total.load(Ordering::Relaxed),
            rejected_total: self.rejected_total.load(Ordering::Relaxed),
            rejections: REJECT_REASONS
                .iter()
                .enumerate()
                .map(|(index, reason)| {
                    (
                        reason.as_str().to_owned(),
                        self.rejections[index].load(Ordering::Relaxed),
                    )
                })
                .collect(),
            validation_duration_nanos_total: self
                .validation_duration_nanos_total
                .load(Ordering::Relaxed),
            nonce_store_entries: self.nonce_store_entries.load(Ordering::Relaxed),
            nonce_store_capacity: self.nonce_store_capacity.load(Ordering::Relaxed),
        }
    }
}

/// Point-in-time capability counters with fixed, non-sensitive labels.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CapabilityMetricsSnapshot {
    /// Validations attempted while capability enforcement was enabled.
    pub requests_total: u64,
    /// Requests that supplied at least one capability token header.
    pub token_present_total: u64,
    /// Requests whose supplied capability token passed validation.
    pub token_valid_total: u64,
    /// Validations that allowed the WebSocket upgrade to proceed.
    pub accepted_total: u64,
    /// Validations that rejected the WebSocket upgrade.
    pub rejected_total: u64,
    /// Rejection counters keyed by stable reason label.
    pub rejections: BTreeMap<String, u64>,
    /// Total validation time in nanoseconds.
    pub validation_duration_nanos_total: u64,
    /// Current nonce-table occupancy.
    pub nonce_store_entries: u64,
    /// Configured nonce-table capacity.
    pub nonce_store_capacity: u64,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct NonceKey {
    node_id: u32,
    nonce: [u8; NONCE_BYTES],
}

#[derive(Default)]
struct NonceStore {
    capacity: usize,
    entries: HashMap<NonceKey, i64>,
    expiries: BTreeMap<i64, Vec<NonceKey>>,
}

impl NonceStore {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            entries: HashMap::new(),
            expiries: BTreeMap::new(),
        }
    }

    fn cleanup(&mut self, now: i64) {
        while self
            .expiries
            .first_key_value()
            .is_some_and(|(expiry, _)| *expiry < now)
        {
            let Some((expiry, keys)) = self.expiries.pop_first() else {
                break;
            };
            for key in keys {
                if self.entries.get(&key) == Some(&expiry) {
                    self.entries.remove(&key);
                }
            }
        }
    }

    fn consume(
        &mut self,
        key: NonceKey,
        expires_at: i64,
        now: i64,
    ) -> Result<(), CapabilityRejectReason> {
        self.cleanup(now);
        if self.entries.contains_key(&key) {
            return Err(CapabilityRejectReason::Replay);
        }
        if self.entries.len() >= self.capacity {
            return Err(CapabilityRejectReason::Capacity);
        }
        self.entries.insert(key, expires_at);
        self.expiries.entry(expires_at).or_default().push(key);
        Ok(())
    }
}

/// Immutable capability policy and keys with shared atomic nonce consumption.
#[derive(Clone)]
pub struct CapabilityValidator {
    mode: CapabilityMode,
    header: String,
    max_ttl_sec: i64,
    clock_skew_sec: i64,
    current: Option<Key>,
    previous: Option<Key>,
    node_id: u32,
    nonce: Arc<Mutex<NonceStore>>,
    metrics: Arc<CapabilityMetrics>,
}

impl fmt::Debug for CapabilityValidator {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CapabilityValidator")
            .field("mode", &self.mode)
            .field("header", &self.header)
            .field("max_ttl_sec", &self.max_ttl_sec)
            .field("clock_skew_sec", &self.clock_skew_sec)
            .field(
                "current_kid",
                &self.current.as_ref().map(|key| key.kid.as_str()),
            )
            .field(
                "previous_kid",
                &self.previous.as_ref().map(|key| key.kid.as_str()),
            )
            .field("node_id", &self.node_id)
            .finish()
    }
}

impl CapabilityValidator {
    /// Build a validator from panel settings and the configured node identifier.
    pub fn from_settings(settings: Option<&CapabilitySettings>, node_id: u32) -> Result<Self> {
        let settings = settings.cloned().unwrap_or_default();
        settings.validate()?;
        if settings.mode != CapabilityMode::Off && node_id == 0 {
            bail!("capability validation requires a non-zero node_id");
        }
        let max_ttl_sec = i64::try_from(settings.max_ttl_sec)
            .map_err(|_| anyhow!("capability max_ttl_sec is too large"))?;
        let clock_skew_sec = i64::try_from(settings.clock_skew_sec)
            .map_err(|_| anyhow!("capability clock_skew_sec is too large"))?;
        let current = settings.current.as_ref().map(Key::try_from).transpose()?;
        let previous = settings.previous.as_ref().map(Key::try_from).transpose()?;
        Ok(Self {
            mode: settings.mode,
            header: settings.header,
            max_ttl_sec,
            clock_skew_sec,
            current,
            previous,
            node_id,
            nonce: Arc::new(Mutex::new(NonceStore::new(DEFAULT_NONCE_CAPACITY))),
            metrics: Arc::new(CapabilityMetrics::default()),
        })
    }

    /// Return the configured enforcement mode.
    pub fn mode(&self) -> CapabilityMode {
        self.mode
    }

    /// Return the configured token header name.
    pub fn header_name(&self) -> &str {
        &self.header
    }

    /// Return a validator with an explicit nonce-table capacity.
    pub fn with_nonce_capacity(mut self, capacity: usize) -> Result<Self> {
        if capacity == 0 {
            bail!("capability nonce capacity must be greater than zero");
        }
        self.nonce = Arc::new(Mutex::new(NonceStore::new(capacity)));
        Ok(self)
    }

    /// Preserve replay-protection state and counters from a previous validator for the same node.
    pub fn inherit_state(&mut self, previous: &Self) {
        if self.node_id == previous.node_id {
            self.nonce = previous.nonce.clone();
            self.metrics = previous.metrics.clone();
        }
    }

    /// Return a point-in-time snapshot of capability counters.
    #[must_use]
    pub fn metrics_snapshot(&self) -> CapabilityMetricsSnapshot {
        self.metrics.snapshot()
    }

    /// Validate all supplied header values and atomically consume a valid nonce.
    pub fn validate(
        &self,
        values: &[&[u8]],
        request: &CapabilityRequest<'_>,
        now: i64,
        max_token_bytes: usize,
    ) -> Result<(), CapabilityRejectReason> {
        if self.mode == CapabilityMode::Off {
            return Ok(());
        }
        let started = Instant::now();
        let token_present = !values.is_empty();
        let result = self.validate_inner(values, request, now, max_token_bytes);
        self.metrics
            .record(token_present, result, started.elapsed());
        let nonce = self.nonce.lock();
        self.metrics
            .set_nonce_usage(nonce.entries.len(), nonce.capacity);
        result
    }

    fn validate_inner(
        &self,
        values: &[&[u8]],
        request: &CapabilityRequest<'_>,
        now: i64,
        max_token_bytes: usize,
    ) -> Result<(), CapabilityRejectReason> {
        if self.mode == CapabilityMode::Required && request.has_early_data {
            return Err(CapabilityRejectReason::EarlyData);
        }
        if values.is_empty() {
            return if self.mode == CapabilityMode::Optional {
                Ok(())
            } else {
                Err(CapabilityRejectReason::Missing)
            };
        }
        if values.len() != 1 {
            return Err(CapabilityRejectReason::Duplicate);
        }
        if values[0].len() > max_token_bytes {
            return Err(CapabilityRejectReason::TooLarge);
        }
        let token =
            std::str::from_utf8(values[0]).map_err(|_| CapabilityRejectReason::Malformed)?;
        let parsed = ParsedToken::parse(token, max_token_bytes)?;
        let payload = Payload::decode(&parsed.payload_bytes)?;
        let key = self.key_for_kid(&payload.kid)?;
        if payload.node_id != self.node_id {
            return Err(CapabilityRejectReason::BindingMismatch);
        }

        if request.raw_request_target != payload.raw_request_target
            || normalize_capability_host(request.host).ok().as_deref()
                != Some(payload.normalized_host.as_str())
        {
            return Err(CapabilityRejectReason::BindingMismatch);
        }
        let request_key = decode_websocket_key(request.sec_websocket_key)
            .map_err(|_| CapabilityRejectReason::BindingMismatch)?;
        if request_key != payload.sec_websocket_key {
            return Err(CapabilityRejectReason::BindingMismatch);
        }
        validate_time_window(
            payload.iat,
            payload.exp,
            now,
            self.clock_skew_sec,
            self.max_ttl_sec,
        )?;

        let mut mac = Hmac::<Sha256>::new_from_slice(&key.secret)
            .map_err(|_| CapabilityRejectReason::Authentication)?;
        mac.update(MAC_DOMAIN);
        mac.update(format!("v1.{}", parsed.payload_b64).as_bytes());
        mac.verify_slice(&parsed.mac_bytes)
            .map_err(|_| CapabilityRejectReason::Authentication)?;

        let expires_at = payload
            .exp
            .checked_add(self.clock_skew_sec)
            .ok_or(CapabilityRejectReason::TimeWindow)?;
        self.nonce.lock().consume(
            NonceKey {
                node_id: payload.node_id,
                nonce: payload.nonce,
            },
            expires_at,
            now,
        )
    }

    fn key_for_kid(&self, kid: &str) -> Result<&Key, CapabilityRejectReason> {
        if self.current.as_ref().is_some_and(|key| key.kid == kid) {
            return self
                .current
                .as_ref()
                .ok_or(CapabilityRejectReason::UnknownKey);
        }
        self.previous
            .as_ref()
            .filter(|key| key.kid == kid)
            .ok_or(CapabilityRejectReason::UnknownKey)
    }
}

struct ParsedToken<'a> {
    payload_b64: &'a str,
    payload_bytes: Vec<u8>,
    mac_bytes: Vec<u8>,
}

impl<'a> ParsedToken<'a> {
    fn parse(token: &'a str, max_token_bytes: usize) -> Result<Self, CapabilityRejectReason> {
        if token.len() > max_token_bytes {
            return Err(CapabilityRejectReason::TooLarge);
        }
        let mut parts = token.split('.');
        let version = parts.next().ok_or(CapabilityRejectReason::Malformed)?;
        let payload_b64 = parts.next().ok_or(CapabilityRejectReason::Malformed)?;
        let mac_b64 = parts.next().ok_or(CapabilityRejectReason::Malformed)?;
        if version != "v1" || parts.next().is_some() || payload_b64.is_empty() || mac_b64.is_empty()
        {
            return Err(CapabilityRejectReason::Malformed);
        }
        let payload_bytes =
            decode_base64url(payload_b64).map_err(|_| CapabilityRejectReason::Malformed)?;
        let mac_bytes = decode_base64url(mac_b64).map_err(|_| CapabilityRejectReason::Malformed)?;
        if mac_bytes.len() != 32 {
            return Err(CapabilityRejectReason::Malformed);
        }
        Ok(Self {
            payload_b64,
            payload_bytes,
            mac_bytes,
        })
    }
}

struct Payload {
    kid: String,
    node_id: u32,
    normalized_host: String,
    raw_request_target: String,
    sec_websocket_key: [u8; WEBSOCKET_KEY_BYTES],
    iat: i64,
    exp: i64,
    nonce: [u8; NONCE_BYTES],
}

impl Payload {
    fn encode(&self) -> Result<Vec<u8>> {
        validate_bounded_text("capability kid", &self.kid, 1, MAX_KID_BYTES)?;
        validate_origin_form(&self.raw_request_target)?;
        let mut output = Vec::new();
        output.push(TOKEN_VERSION);
        push_u8_bytes(&mut output, self.kid.as_bytes())?;
        output.extend_from_slice(&self.node_id.to_be_bytes());
        push_u8_bytes(&mut output, b"GET")?;
        push_u8_bytes(&mut output, b"wss")?;
        push_u16_bytes(&mut output, self.normalized_host.as_bytes())?;
        push_u16_bytes(&mut output, self.raw_request_target.as_bytes())?;
        push_u8_bytes(&mut output, &self.sec_websocket_key)?;
        output.extend_from_slice(&self.iat.to_be_bytes());
        output.extend_from_slice(&self.exp.to_be_bytes());
        push_u8_bytes(&mut output, &self.nonce)?;
        Ok(output)
    }

    fn decode(bytes: &[u8]) -> Result<Self, CapabilityRejectReason> {
        let mut reader = Reader::new(bytes);
        if reader.u8()? != TOKEN_VERSION {
            return Err(CapabilityRejectReason::Malformed);
        }
        let kid_bytes = reader.u8_bytes()?;
        let kid = decode_utf8(kid_bytes, "kid", 1, MAX_KID_BYTES)?;
        let node_id = reader.u32()?;
        let method = decode_utf8(reader.u8_bytes()?, "method", 3, 3)?;
        let scheme = decode_utf8(reader.u8_bytes()?, "scheme", 3, 3)?;
        if method != "GET" || scheme != "wss" {
            return Err(CapabilityRejectReason::Malformed);
        }
        let host_bytes = reader.u16_bytes()?;
        let normalized_host = decode_utf8(host_bytes, "normalized_host", 1, 255)?;
        if normalize_capability_host(&normalized_host)
            .map_err(|_| CapabilityRejectReason::Malformed)?
            != normalized_host
        {
            return Err(CapabilityRejectReason::Malformed);
        }
        let target_bytes = reader.u16_bytes()?;
        let raw_request_target = String::from_utf8(target_bytes.to_vec())
            .map_err(|_| CapabilityRejectReason::Malformed)?;
        validate_origin_form(&raw_request_target).map_err(|_| CapabilityRejectReason::Malformed)?;
        let key_bytes = reader.u8_bytes()?;
        let sec_websocket_key: [u8; WEBSOCKET_KEY_BYTES] = key_bytes
            .try_into()
            .map_err(|_| CapabilityRejectReason::Malformed)?;
        let iat = reader.i64()?;
        let exp = reader.i64()?;
        let nonce_bytes = reader.u8_bytes()?;
        let nonce: [u8; NONCE_BYTES] = nonce_bytes
            .try_into()
            .map_err(|_| CapabilityRejectReason::Malformed)?;
        if !reader.is_empty() || exp <= iat {
            return Err(CapabilityRejectReason::Malformed);
        }
        Ok(Self {
            kid,
            node_id,
            normalized_host,
            raw_request_target,
            sec_websocket_key,
            iat,
            exp,
            nonce,
        })
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    fn is_empty(&self) -> bool {
        self.offset == self.bytes.len()
    }

    fn take(&mut self, length: usize) -> Result<&'a [u8], CapabilityRejectReason> {
        let end = self
            .offset
            .checked_add(length)
            .ok_or(CapabilityRejectReason::Malformed)?;
        if end > self.bytes.len() {
            return Err(CapabilityRejectReason::Malformed);
        }
        let value = &self.bytes[self.offset..end];
        self.offset = end;
        Ok(value)
    }

    fn u8(&mut self) -> Result<u8, CapabilityRejectReason> {
        Ok(self.take(1)?[0])
    }

    fn u32(&mut self) -> Result<u32, CapabilityRejectReason> {
        let bytes: [u8; 4] = self
            .take(4)?
            .try_into()
            .map_err(|_| CapabilityRejectReason::Malformed)?;
        Ok(u32::from_be_bytes(bytes))
    }

    fn i64(&mut self) -> Result<i64, CapabilityRejectReason> {
        let bytes: [u8; 8] = self
            .take(8)?
            .try_into()
            .map_err(|_| CapabilityRejectReason::Malformed)?;
        Ok(i64::from_be_bytes(bytes))
    }

    fn u8_bytes(&mut self) -> Result<&'a [u8], CapabilityRejectReason> {
        let length = usize::from(self.u8()?);
        self.take(length)
    }

    fn u16_bytes(&mut self) -> Result<&'a [u8], CapabilityRejectReason> {
        let bytes: [u8; 2] = self
            .take(2)?
            .try_into()
            .map_err(|_| CapabilityRejectReason::Malformed)?;
        self.take(usize::from(u16::from_be_bytes(bytes)))
    }
}

fn decode_utf8(
    bytes: &[u8],
    field: &str,
    minimum: usize,
    maximum: usize,
) -> Result<String, CapabilityRejectReason> {
    let value = std::str::from_utf8(bytes).map_err(|_| CapabilityRejectReason::Malformed)?;
    validate_bounded_text(field, value, minimum, maximum)
        .map_err(|_| CapabilityRejectReason::Malformed)?;
    Ok(value.to_owned())
}

fn validate_bounded_text(field: &str, value: &str, minimum: usize, maximum: usize) -> Result<()> {
    let length = value.len();
    if length < minimum || length > maximum {
        bail!("{field} length must be between {minimum} and {maximum} bytes");
    }
    if value.bytes().any(|byte| matches!(byte, b'\r' | b'\n' | 0)) {
        bail!("{field} contains a forbidden byte");
    }
    Ok(())
}

fn push_u8_bytes(output: &mut Vec<u8>, bytes: &[u8]) -> Result<()> {
    let length = u8::try_from(bytes.len()).map_err(|_| anyhow!("length exceeds u8"))?;
    output.push(length);
    output.extend_from_slice(bytes);
    Ok(())
}

fn push_u16_bytes(output: &mut Vec<u8>, bytes: &[u8]) -> Result<()> {
    let length = u16::try_from(bytes.len()).map_err(|_| anyhow!("length exceeds u16"))?;
    output.extend_from_slice(&length.to_be_bytes());
    output.extend_from_slice(bytes);
    Ok(())
}

fn decode_base64url(value: &str) -> Result<Vec<u8>> {
    if value.is_empty() || !value.is_ascii() || value.contains('=') {
        bail!("invalid unpadded Base64URL");
    }
    let decoded = URL_SAFE_NO_PAD.decode(value).context("decode Base64URL")?;
    if URL_SAFE_NO_PAD.encode(&decoded) != value {
        bail!("non-canonical Base64URL");
    }
    Ok(decoded)
}

fn decode_websocket_key(value: &str) -> Result<[u8; WEBSOCKET_KEY_BYTES]> {
    let decoded = STANDARD.decode(value).context("decode WebSocket key")?;
    if decoded.len() != WEBSOCKET_KEY_BYTES || STANDARD.encode(&decoded) != value {
        bail!("invalid WebSocket key");
    }
    decoded
        .try_into()
        .map_err(|_| anyhow!("invalid WebSocket key length"))
}

fn validate_origin_form(value: &str) -> Result<()> {
    if !value.starts_with('/')
        || value.contains('#')
        || value.bytes().any(|byte| byte <= b' ' || byte == 0x7f)
    {
        bail!("request target must be a valid origin-form target");
    }
    Ok(())
}

/// Normalize an ASCII DNS Host value according to capability-token v1 rules.
///
/// The result is lowercase, has one optional trailing dot removed, and omits the
/// default HTTPS port. IP literals, user information, whitespace, commas, and
/// non-default ports are rejected.
pub fn normalize_capability_host(value: &str) -> Result<String> {
    if value.is_empty()
        || value.len() > 260
        || value.bytes().any(|byte| {
            byte <= b' ' || byte == 0x7f || matches!(byte, b',' | b'@' | b'/' | b'\\' | b'?')
        })
    {
        bail!("invalid Host value");
    }
    let name = if let Some((name, port)) = value.rsplit_once(':') {
        if name.contains(':') || port != "443" {
            bail!("only default port 443 is allowed");
        }
        name
    } else {
        value
    };
    let name = name.strip_suffix('.').unwrap_or(name);
    if name.is_empty() || name.len() > 253 {
        bail!("invalid DNS name length");
    }
    let name = name.to_ascii_lowercase();
    if name.parse::<IpAddr>().is_ok() {
        bail!("IP literal Host values are not allowed");
    }
    for label in name.split('.') {
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            bail!("invalid ASCII DNS label");
        }
    }
    Ok(name)
}

fn validate_time_window(
    iat: i64,
    exp: i64,
    now: i64,
    clock_skew_sec: i64,
    max_ttl_sec: i64,
) -> Result<(), CapabilityRejectReason> {
    if exp <= iat {
        return Err(CapabilityRejectReason::Malformed);
    }
    let lifetime = exp
        .checked_sub(iat)
        .ok_or(CapabilityRejectReason::TimeWindow)?;
    if lifetime > max_ttl_sec
        || iat > now.saturating_add(clock_skew_sec)
        || exp < now.saturating_sub(clock_skew_sec)
    {
        return Err(CapabilityRejectReason::TimeWindow);
    }
    Ok(())
}

/// Mint a capability token for tests, probes, and trusted clients.
///
/// The secret must be exactly 32 bytes. The host is normalized before encoding,
/// while the request target and WebSocket key are preserved exactly.
#[allow(clippy::too_many_arguments)]
pub fn mint_capability_token(
    secret: &[u8],
    kid: &str,
    node_id: u32,
    host: &str,
    raw_request_target: &str,
    sec_websocket_key: &str,
    iat: i64,
    exp: i64,
    nonce: [u8; NONCE_BYTES],
) -> Result<String> {
    if secret.len() != SECRET_BYTES {
        bail!("capability secret must be exactly 32 bytes");
    }
    if exp <= iat {
        bail!("capability exp must be greater than iat");
    }
    let payload = Payload {
        kid: kid.to_owned(),
        node_id,
        normalized_host: normalize_capability_host(host)?,
        raw_request_target: raw_request_target.to_owned(),
        sec_websocket_key: decode_websocket_key(sec_websocket_key)?,
        iat,
        exp,
        nonce,
    };
    let payload_bytes = payload.encode()?;
    let payload_b64 = URL_SAFE_NO_PAD.encode(payload_bytes);
    let mut mac = Hmac::<Sha256>::new_from_slice(secret).context("initialize capability HMAC")?;
    mac.update(MAC_DOMAIN);
    mac.update(format!("v1.{payload_b64}").as_bytes());
    let mac_b64 = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
    Ok(format!("v1.{payload_b64}.{mac_b64}"))
}

/// Return the current Unix time in seconds, saturating at the epoch on error.
pub fn unix_time_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| i64::try_from(duration.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    const SECRET_B64: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8";
    const KEY_B64: &str = "AAECAwQFBgcICQoLDA0ODw==";
    const PAYLOAD_B64: &str = "AQhrMjAyNi0wMQAAAAoDR0VUA3dzcwAPaGsyLmV4YW1wbGUuY29tAAwvY2RuLWFwaT94PTEQAAECAwQFBgcICQoLDA0ODwAAAABrDMkAAAAAAGsMyiwQ8PHy8_T19vf4-fr7_P3-_w";
    const MAC_B64: &str = "W0UBcECv5kBsONuFMxaNjBGcensSx1ydRsFUCrba578";
    const TOKEN: &str = "v1.AQhrMjAyNi0wMQAAAAoDR0VUA3dzcwAPaGsyLmV4YW1wbGUuY29tAAwvY2RuLWFwaT94PTEQAAECAwQFBgcICQoLDA0ODwAAAABrDMkAAAAAAGsMyiwQ8PHy8_T19vf4-fr7_P3-_w.W0UBcECv5kBsONuFMxaNjBGcensSx1ydRsFUCrba578";

    fn secret() -> [u8; 32] {
        decode_base64url(SECRET_B64).unwrap().try_into().unwrap()
    }

    fn settings(mode: CapabilityMode) -> CapabilitySettings {
        CapabilitySettings {
            mode,
            header: DEFAULT_HEADER.to_owned(),
            max_ttl_sec: 300,
            clock_skew_sec: 120,
            node_id: None,
            current: Some(CapabilityKey {
                kid: "k2026-01".to_owned(),
                secret: SECRET_B64.to_owned(),
            }),
            previous: None,
        }
    }

    fn request() -> CapabilityRequest<'static> {
        CapabilityRequest {
            host: "HK2.EXAMPLE.COM.:443",
            raw_request_target: "/cdn-api?x=1",
            sec_websocket_key: KEY_B64,
            has_early_data: false,
        }
    }

    fn token_with_nonce(nonce: u8, iat: i64, exp: i64) -> String {
        mint_capability_token(
            &secret(),
            "k2026-01",
            10,
            "hk2.example.com",
            "/cdn-api?x=1",
            KEY_B64,
            iat,
            exp,
            [nonce; 16],
        )
        .unwrap()
    }

    #[test]
    fn fixed_vector_round_trips_exactly() {
        let token = mint_capability_token(
            &secret(),
            "k2026-01",
            10,
            "hk2.example.com",
            "/cdn-api?x=1",
            KEY_B64,
            1_796_000_000,
            1_796_000_300,
            [
                0xf0, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa, 0xfb, 0xfc, 0xfd,
                0xfe, 0xff,
            ],
        )
        .unwrap();
        assert_eq!(token, TOKEN);

        let parsed = ParsedToken::parse(TOKEN, 8192).unwrap();
        assert_eq!(parsed.payload_b64, PAYLOAD_B64);
        assert_eq!(parsed.mac_bytes, decode_base64url(MAC_B64).unwrap());
        let payload = Payload::decode(&parsed.payload_bytes).unwrap();
        assert_eq!(payload.kid, "k2026-01");
        assert_eq!(payload.node_id, 10);
        assert_eq!(payload.normalized_host, "hk2.example.com");
        assert_eq!(payload.raw_request_target, "/cdn-api?x=1");
        assert_eq!(
            payload.sec_websocket_key,
            decode_websocket_key(KEY_B64).unwrap()
        );
        assert_eq!(payload.iat, 1_796_000_000);
        assert_eq!(payload.exp, 1_796_000_300);
        assert_eq!(
            payload.nonce,
            [
                0xf0, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa, 0xfb, 0xfc, 0xfd,
                0xfe, 0xff
            ]
        );
    }

    #[test]
    fn strict_decoding_rejects_noncanonical_and_trailing_data() {
        assert!(ParsedToken::parse(&TOKEN.replace("v1.", "v2."), 8192).is_err());
        assert!(ParsedToken::parse(&format!("{TOKEN}="), 8192).is_err());
        assert!(ParsedToken::parse(&format!("{TOKEN}.extra"), 8192).is_err());
        assert!(ParsedToken::parse(TOKEN, TOKEN.len() - 1).is_err());

        let parsed = ParsedToken::parse(TOKEN, 8192).unwrap();
        let mut trailing = parsed.payload_bytes.clone();
        trailing.push(0);
        assert!(Payload::decode(&trailing).is_err());
        assert!(Payload::decode(&parsed.payload_bytes[..parsed.payload_bytes.len() - 1]).is_err());
    }

    #[test]
    fn host_normalization_is_strict() {
        assert_eq!(
            normalize_capability_host("HK2.Example.COM.:443").unwrap(),
            "hk2.example.com"
        );
        assert_eq!(
            normalize_capability_host("xn--bcher-kva.example").unwrap(),
            "xn--bcher-kva.example"
        );
        for invalid in [
            "127.0.0.1",
            "::1",
            "user@example.com",
            "example.com:444",
            "example.com,evil.com",
            "example..com",
            "-example.com",
            "example-.com",
            "example.com..",
            "example.com ",
        ] {
            assert!(
                normalize_capability_host(invalid).is_err(),
                "accepted {invalid}"
            );
        }
    }

    #[test]
    fn validation_enforces_time_binding_and_replay() {
        let validator =
            CapabilityValidator::from_settings(Some(&settings(CapabilityMode::Required)), 10)
                .unwrap();
        let values = [TOKEN.as_bytes()];
        assert_eq!(
            validator.validate(&values, &request(), 1_796_000_000, 8192),
            Ok(())
        );
        assert_eq!(
            validator.validate(&values, &request(), 1_796_000_000, 8192),
            Err(CapabilityRejectReason::Replay)
        );

        let validator =
            CapabilityValidator::from_settings(Some(&settings(CapabilityMode::Required)), 10)
                .unwrap();
        let mut wrong_host = request();
        wrong_host.host = "evil.example.com";
        assert_eq!(
            validator.validate(&values, &wrong_host, 1_796_000_000, 8192),
            Err(CapabilityRejectReason::BindingMismatch)
        );
        let mut wrong_target = request();
        wrong_target.raw_request_target = "/other?x=1";
        assert_eq!(
            validator.validate(&values, &wrong_target, 1_796_000_000, 8192),
            Err(CapabilityRejectReason::BindingMismatch)
        );
        let mut wrong_key = request();
        wrong_key.sec_websocket_key = "AAECAwQFBgcICQoLDA0ODx==";
        assert_eq!(
            validator.validate(&values, &wrong_key, 1_796_000_000, 8192),
            Err(CapabilityRejectReason::BindingMismatch)
        );
        assert_eq!(
            validator.validate(&values, &request(), 1_796_000_421, 8192),
            Err(CapabilityRejectReason::TimeWindow)
        );
        assert_eq!(
            validator.validate(&values, &request(), 1_795_999_879, 8192),
            Err(CapabilityRejectReason::TimeWindow)
        );
        assert_eq!(
            validator.validate(&values, &request(), 1_796_000_120, 8192),
            Ok(())
        );
    }

    #[test]
    fn nonce_remains_replay_protected_through_inclusive_time_boundary() {
        let validator =
            CapabilityValidator::from_settings(Some(&settings(CapabilityMode::Required)), 10)
                .unwrap();
        let values = [TOKEN.as_bytes()];
        assert_eq!(
            validator.validate(&values, &request(), 1_796_000_000, 8192),
            Ok(())
        );
        assert_eq!(
            validator.validate(&values, &request(), 1_796_000_420, 8192),
            Err(CapabilityRejectReason::Replay)
        );
        assert_eq!(
            validator.validate(&values, &request(), 1_796_000_421, 8192),
            Err(CapabilityRejectReason::TimeWindow)
        );
    }

    #[test]
    fn modes_headers_and_early_data_follow_adr() {
        let optional =
            CapabilityValidator::from_settings(Some(&settings(CapabilityMode::Optional)), 10)
                .unwrap();
        assert_eq!(
            optional.validate(&[], &request(), 1_796_000_000, 8192),
            Ok(())
        );
        let required =
            CapabilityValidator::from_settings(Some(&settings(CapabilityMode::Required)), 10)
                .unwrap();
        assert_eq!(
            required.validate(&[], &request(), 1_796_000_000, 8192),
            Err(CapabilityRejectReason::Missing)
        );
        assert_eq!(
            required.validate(
                &[TOKEN.as_bytes(), TOKEN.as_bytes()],
                &request(),
                1_796_000_000,
                8192
            ),
            Err(CapabilityRejectReason::Duplicate)
        );
        let mut early = request();
        early.has_early_data = true;
        assert_eq!(
            required.validate(&[TOKEN.as_bytes()], &early, 1_796_000_000, 8192),
            Err(CapabilityRejectReason::EarlyData)
        );
        let off = CapabilityValidator::from_settings(None, 0).unwrap();
        assert_eq!(off.validate(&[b"bad"], &early, 0, 0), Ok(()));
    }

    #[test]
    fn metrics_count_fixed_results_and_survive_validator_inheritance() {
        let validator =
            CapabilityValidator::from_settings(Some(&settings(CapabilityMode::Required)), 10)
                .unwrap();
        assert_eq!(
            validator.validate(&[], &request(), 1_796_000_000, 8192),
            Err(CapabilityRejectReason::Missing)
        );
        assert_eq!(
            validator.validate(&[TOKEN.as_bytes()], &request(), 1_796_000_000, 8192),
            Ok(())
        );
        assert_eq!(
            validator.validate(&[TOKEN.as_bytes()], &request(), 1_796_000_000, 8192),
            Err(CapabilityRejectReason::Replay)
        );
        let snapshot = validator.metrics_snapshot();
        assert_eq!(snapshot.requests_total, 3);
        assert_eq!(snapshot.token_present_total, 2);
        assert_eq!(snapshot.token_valid_total, 1);
        assert_eq!(snapshot.accepted_total, 1);
        assert_eq!(snapshot.rejected_total, 2);
        assert_eq!(snapshot.rejections["missing"], 1);
        assert_eq!(snapshot.rejections["replay"], 1);
        assert_eq!(snapshot.nonce_store_entries, 1);
        assert_eq!(snapshot.nonce_store_capacity, DEFAULT_NONCE_CAPACITY as u64);

        let mut inherited =
            CapabilityValidator::from_settings(Some(&settings(CapabilityMode::Required)), 10)
                .unwrap();
        inherited.inherit_state(&validator);
        assert_eq!(inherited.metrics_snapshot(), snapshot);
    }

    #[test]
    fn optional_metrics_distinguish_legacy_and_valid_token_requests() {
        let validator =
            CapabilityValidator::from_settings(Some(&settings(CapabilityMode::Optional)), 10)
                .unwrap();
        assert_eq!(
            validator.validate(&[], &request(), 1_796_000_000, 8192),
            Ok(())
        );
        assert_eq!(
            validator.validate(&[TOKEN.as_bytes()], &request(), 1_796_000_000, 8192),
            Ok(())
        );
        assert_eq!(
            validator.validate(&[b"invalid".as_slice()], &request(), 1_796_000_000, 8192),
            Err(CapabilityRejectReason::Malformed)
        );
        let snapshot = validator.metrics_snapshot();
        assert_eq!(snapshot.requests_total, 3);
        assert_eq!(snapshot.token_present_total, 2);
        assert_eq!(snapshot.token_valid_total, 1);
        assert_eq!(snapshot.accepted_total, 2);
        assert_eq!(snapshot.rejected_total, 1);
        assert_eq!(snapshot.rejections["malformed"], 1);
    }

    #[test]
    fn nonce_consumption_is_atomic_under_concurrency() {
        let validator = Arc::new(
            CapabilityValidator::from_settings(Some(&settings(CapabilityMode::Required)), 10)
                .unwrap(),
        );
        let barrier = Arc::new(Barrier::new(16));
        let mut handles = Vec::new();
        for _ in 0..16 {
            let validator = validator.clone();
            let barrier = barrier.clone();
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                validator.validate(&[TOKEN.as_bytes()], &request(), 1_796_000_000, 8192)
            }));
        }
        let successes = handles
            .into_iter()
            .filter_map(|handle| handle.join().ok())
            .filter(|result| result.is_ok())
            .count();
        assert_eq!(successes, 1);
    }

    #[test]
    fn full_nonce_table_fails_closed_and_expired_entries_are_cleaned() {
        let validator =
            CapabilityValidator::from_settings(Some(&settings(CapabilityMode::Required)), 10)
                .unwrap()
                .with_nonce_capacity(1)
                .unwrap();
        let first = token_with_nonce(1, 1_796_000_000, 1_796_000_300);
        assert_eq!(
            validator.validate(&[first.as_bytes()], &request(), 1_796_000_000, 8192),
            Ok(())
        );
        let second = token_with_nonce(2, 1_796_000_000, 1_796_000_300);
        assert_eq!(
            validator.validate(&[second.as_bytes()], &request(), 1_796_000_000, 8192),
            Err(CapabilityRejectReason::Capacity)
        );
        let third = token_with_nonce(3, 1_796_000_421, 1_796_000_721);
        assert_eq!(
            validator.validate(&[third.as_bytes()], &request(), 1_796_000_421, 8192),
            Ok(())
        );
    }

    #[test]
    fn current_and_previous_keys_support_rotation() {
        let mut configured = settings(CapabilityMode::Required);
        configured.previous = Some(CapabilityKey {
            kid: "old".to_owned(),
            secret: SECRET_B64.to_owned(),
        });
        let validator = CapabilityValidator::from_settings(Some(&configured), 10).unwrap();
        let current = token_with_nonce(4, 1_796_000_000, 1_796_000_300);
        assert_eq!(
            validator.validate(&[current.as_bytes()], &request(), 1_796_000_000, 8192),
            Ok(())
        );
        let previous = mint_capability_token(
            &secret(),
            "old",
            10,
            "hk2.example.com",
            "/cdn-api?x=1",
            KEY_B64,
            1_796_000_000,
            1_796_000_300,
            [5; 16],
        )
        .unwrap();
        assert_eq!(
            validator.validate(&[previous.as_bytes()], &request(), 1_796_000_000, 8192),
            Ok(())
        );
        let unknown = mint_capability_token(
            &secret(),
            "unknown",
            10,
            "hk2.example.com",
            "/cdn-api?x=1",
            KEY_B64,
            1_796_000_000,
            1_796_000_300,
            [6; 16],
        )
        .unwrap();
        assert_eq!(
            validator.validate(&[unknown.as_bytes()], &request(), 1_796_000_000, 8192),
            Err(CapabilityRejectReason::UnknownKey)
        );
    }

    #[test]
    fn debug_output_redacts_secrets() {
        let configured = settings(CapabilityMode::Required);
        let debug = format!("{configured:?}");
        assert!(!debug.contains(SECRET_B64));
        let validator = CapabilityValidator::from_settings(Some(&configured), 10).unwrap();
        assert!(!format!("{validator:?}").contains(SECRET_B64));
    }
}
