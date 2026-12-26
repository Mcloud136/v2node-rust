//! VLESS command 3 multipath tunnel server (MClash contract, frozen 2026-12-25).
//!
//! One logical TCP stream is carried by one or more VLESS lanes (independent
//! XHTTP stream-up connections) that share a per-node `conn_id -> Session`
//! table. Frames are ordered by byte offset: client data is reassembled before
//! being written to the single upstream target TCP connection, and target data
//! is sliced and multiplexed back across healthy lanes with cumulative ACK and
//! timeout retransmission.
//!
//! Wire format, codes and resource limits follow
//! `MClash/docs/multipath-server-contract.md`. Command 1/2 paths are untouched.

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    net::IpAddr,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use bytes::{Buf, BufMut, Bytes, BytesMut};
use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadHalf, WriteHalf},
    net::TcpStream,
    sync::{mpsc, oneshot},
    time::{sleep_until, timeout},
};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info};
use uuid::Uuid;

use crate::{
    state::{RateBucket, TrafficStorage, UserEntry},
    vless::{TargetAddress, VlessContext, open_target_connection},
};

// ---------------------------------------------------------------------------
// Protocol constants
// ---------------------------------------------------------------------------

/// VLESS command byte for multipath.
pub(crate) const VLESS_CMD_MULTIPATH: u8 = 3;

pub(crate) const FRAME_HEADER_LEN: usize = 20;
pub(crate) const MAX_MP_PAYLOAD: usize = 65536;
pub(crate) const MP_VERSION: u8 = 1;
pub(crate) const DEFAULT_DATA_PAYLOAD: u32 = 16384;

pub(crate) const FT_HELLO: u8 = 0x01;
pub(crate) const FT_JOIN: u8 = 0x02;
pub(crate) const FT_ACCEPT: u8 = 0x81;
pub(crate) const FT_REJECT: u8 = 0x82;
pub(crate) const FT_DATA: u8 = 0x10;
pub(crate) const FT_ACK: u8 = 0x11;
pub(crate) const FT_PING: u8 = 0x12;
pub(crate) const FT_PONG: u8 = 0x13;
pub(crate) const FT_RST: u8 = 0x14;

/// DATA flag: FIN at `offset` (stream total length, payload empty).
pub(crate) const DATA_FLAG_FIN: u8 = 0x01;

pub(crate) const REJECT_UNSUPPORTED_VERSION: u16 = 1;
pub(crate) const REJECT_TARGET_MISMATCH: u16 = 3;
pub(crate) const REJECT_UNKNOWN_SESSION: u16 = 4;
pub(crate) const REJECT_QUOTA: u16 = 5;
pub(crate) const REJECT_OWNER_MISMATCH: u16 = 6;

pub(crate) const RST_NORMAL: u16 = 0;
pub(crate) const RST_PROTOCOL_ERROR: u16 = 1;
pub(crate) const RST_INTERNAL_ERROR: u16 = 2;
pub(crate) const RST_TIMEOUT: u16 = 3;

/// Per-session server-side receive window (client -> target direction).
pub(crate) const MAX_RECV_WINDOW: u32 = 4 * 1024 * 1024;
/// Per-session retransmission cache cap (target -> client direction).
pub(crate) const MAX_RETRANS_BYTES: usize = 4 * 1024 * 1024;
/// Per-lane buffer reserve: lane outbound queue, read buffer and metadata.
pub(crate) const PER_LANE_RESERVE: usize = 256 * 1024;
/// Per-session lane cap (primary lane 0 plus up to 7 JOIN lanes).
pub(crate) const MAX_LANES: usize = 8;
/// Process-wide session cap (per node runtime).
pub(crate) const MAX_SESSIONS: usize = 32;
/// Process-wide memory budget for multipath session buffers
/// (`MAX_SESSIONS * SESSION_RESERVATION` = 320 MiB).
pub(crate) const SESSION_MEMORY_BUDGET: usize = MAX_SESSIONS * SESSION_RESERVATION;
/// Conservative reservation per session: receive window + retransmit cache
/// + per-lane reserve (`4 MiB + 4 MiB + 8 * 256 KiB` = 10 MiB).
pub(crate) const SESSION_RESERVATION: usize =
    MAX_RECV_WINDOW as usize + MAX_RETRANS_BYTES + MAX_LANES * PER_LANE_RESERVE;

pub(crate) const RTO_INITIAL: Duration = Duration::from_millis(300);
pub(crate) const RTO_MAX: Duration = Duration::from_secs(5);
/// Last-lane-closed TTL while the session still has in-flight/unacked data,
/// reassembly gaps or a half-close (waits for a client `JOIN`).
pub(crate) const LAST_LANE_TTL: Duration = Duration::from_secs(45);
/// Last-lane-closed TTL for a completely idle session (no in-flight data,
/// no reassembly gap, no pending target bytes, no FIN half-close).
pub(crate) const LAST_LANE_IDLE_TTL: Duration = Duration::from_secs(5);
pub(crate) const PROGRESS_TIMEOUT: Duration = Duration::from_secs(60);
pub(crate) const HALF_CLOSE_TTL: Duration = Duration::from_secs(120);

/// Cap on out-of-order reassembly fragments (16 KiB frames need at most 256
/// fragments within the 4 MiB window). Excess fragments are dropped.
const MAX_RECV_FRAGMENTS: usize = 1024;
/// Frames queued per lane outbound channel (bounded lane backpressure).
const LANE_OUT_QUEUE: usize = 64;
/// Messages queued actor-side (bounded inbound backpressure).
const ACTOR_QUEUE: usize = 128;
/// Retry wake-up interval when a lane queue is momentarily full.
const RETRY_DELAY: Duration = Duration::from_millis(10);
/// Read chunk for target TCP reads (upper bound for one DATA payload).
const READ_CHUNK: usize = DEFAULT_DATA_PAYLOAD as usize;
/// Timeout for the first frame (HELLO/JOIN) of a lane beyond the VLESS header.
const JOIN_REPLY_TIMEOUT: Duration = Duration::from_secs(5);

// ---------------------------------------------------------------------------
// Limits / statistics / manager
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(crate) struct MultipathLimits {
    pub(crate) max_sessions: usize,
    pub(crate) max_lanes: usize,
    pub(crate) memory_budget: usize,
    pub(crate) session_reservation: usize,
    pub(crate) recv_window: u32,
    pub(crate) retrans_limit: usize,
    pub(crate) rto_initial: Duration,
    pub(crate) rto_max: Duration,
    pub(crate) last_lane_ttl: Duration,
    /// Last-lane-closed TTL used when the session is completely idle.
    pub(crate) last_lane_idle_ttl: Duration,
    pub(crate) progress_timeout: Duration,
    pub(crate) half_close_ttl: Duration,
}

impl Default for MultipathLimits {
    fn default() -> Self {
        Self {
            max_sessions: MAX_SESSIONS,
            max_lanes: MAX_LANES,
            memory_budget: SESSION_MEMORY_BUDGET,
            session_reservation: SESSION_RESERVATION,
            recv_window: MAX_RECV_WINDOW,
            retrans_limit: MAX_RETRANS_BYTES,
            rto_initial: RTO_INITIAL,
            rto_max: RTO_MAX,
            last_lane_ttl: LAST_LANE_TTL,
            last_lane_idle_ttl: LAST_LANE_IDLE_TTL,
            progress_timeout: PROGRESS_TIMEOUT,
            half_close_ttl: HALF_CLOSE_TTL,
        }
    }
}

/// Process-level multipath counters (observed by tests and debug tooling).
#[derive(Debug, Default)]
pub(crate) struct MultipathStats {
    pub(crate) sessions_active: AtomicU64,
    pub(crate) lanes_active: AtomicU64,
    pub(crate) hello_ok: AtomicU64,
    pub(crate) join_ok: AtomicU64,
    pub(crate) reject_codes: [AtomicU64; 7],
    pub(crate) rst_codes: [AtomicU64; 4],
    pub(crate) retransmits: AtomicU64,
    pub(crate) quota_rejects: AtomicU64,
    pub(crate) sessions_closed: AtomicU64,
    pub(crate) lanes_closed: AtomicU64,
    pub(crate) data_dropped: AtomicU64,
}

impl MultipathStats {
    fn inc_reject(&self, code: u16) {
        if let Some(slot) = self.reject_codes.get(usize::from(code)) {
            slot.fetch_add(1, Ordering::Relaxed);
        }
        if code == REJECT_QUOTA {
            self.quota_rejects.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn inc_rst(&self, code: u16) {
        if let Some(slot) = self.rst_codes.get(usize::from(code)) {
            slot.fetch_add(1, Ordering::Relaxed);
        }
    }
}

struct SessionEntry {
    owner: Uuid,
    target_key: Vec<u8>,
    tx: mpsc::Sender<SessionMsg>,
    pending: bool,
}

#[derive(Default)]
struct ManagerState {
    sessions: HashMap<[u8; 16], SessionEntry>,
    reserved_bytes: usize,
}

enum JoinLookup {
    Unknown,
    OwnerMismatch,
    Ready(mpsc::Sender<SessionMsg>),
}

/// Process-wide multipath session table (one per node runtime).
pub(crate) struct MultipathManager {
    state: Mutex<ManagerState>,
    pub(crate) stats: MultipathStats,
    pub(crate) limits: MultipathLimits,
}

impl Default for MultipathManager {
    fn default() -> Self {
        Self::new()
    }
}

impl MultipathManager {
    pub(crate) fn new() -> Self {
        Self::with_limits(MultipathLimits::default())
    }

    pub(crate) fn with_limits(limits: MultipathLimits) -> Self {
        Self {
            state: Mutex::new(ManagerState::default()),
            stats: MultipathStats::default(),
            limits,
        }
    }

    /// Current number of live (including handshaking) sessions.
    #[allow(dead_code)]
    pub(crate) fn session_count(&self) -> usize {
        self.state.lock().sessions.len()
    }

    /// Currently reserved multipath buffer bytes.
    #[allow(dead_code)]
    pub(crate) fn reserved_bytes(&self) -> usize {
        self.state.lock().reserved_bytes
    }

    fn reserve_session(
        &self,
        conn_id: &[u8; 16],
        owner: Uuid,
        target_key: Vec<u8>,
        tx: mpsc::Sender<SessionMsg>,
    ) -> Result<(), u16> {
        let mut state = self.state.lock();
        if state.sessions.contains_key(conn_id) {
            self.stats.inc_reject(REJECT_OWNER_MISMATCH);
            return Err(REJECT_OWNER_MISMATCH);
        }
        let reservation = self.limits.session_reservation;
        if state.sessions.len() >= self.limits.max_sessions
            || state.reserved_bytes.saturating_add(reservation) > self.limits.memory_budget
        {
            self.stats.inc_reject(REJECT_QUOTA);
            return Err(REJECT_QUOTA);
        }
        state.reserved_bytes += reservation;
        state.sessions.insert(
            *conn_id,
            SessionEntry {
                owner,
                target_key,
                tx,
                pending: true,
            },
        );
        Ok(())
    }

    fn mark_ready(&self, conn_id: &[u8; 16]) {
        if let Some(entry) = self.state.lock().sessions.get_mut(conn_id) {
            entry.pending = false;
        }
    }

    fn remove_session(&self, conn_id: &[u8; 16], tx: &mpsc::Sender<SessionMsg>) {
        let mut state = self.state.lock();
        let matches = state
            .sessions
            .get(conn_id)
            .is_some_and(|entry| entry.tx.same_channel(tx));
        if matches {
            state.sessions.remove(conn_id);
            state.reserved_bytes = state
                .reserved_bytes
                .saturating_sub(self.limits.session_reservation);
        }
    }

    fn lookup_join(&self, conn_id: &[u8; 16], owner: Uuid, target_key: &[u8]) -> JoinLookup {
        let state = self.state.lock();
        let Some(entry) = state.sessions.get(conn_id) else {
            return JoinLookup::Unknown;
        };
        if entry.pending {
            return JoinLookup::Unknown;
        }
        if entry.owner != owner || entry.target_key.as_slice() != target_key {
            return JoinLookup::OwnerMismatch;
        }
        JoinLookup::Ready(entry.tx.clone())
    }
}

/// Log the applied multipath quota once at node startup.
pub(crate) fn log_quota(node_id: &i32) {
    let limits = MultipathLimits::default();
    info!(
        node_id,
        max_sessions = limits.max_sessions,
        max_lanes = limits.max_lanes,
        recv_window = limits.recv_window,
        retrans_limit = limits.retrans_limit,
        memory_budget = limits.memory_budget,
        last_lane_ttl = limits.last_lane_ttl.as_secs(),
        last_lane_idle_ttl = limits.last_lane_idle_ttl.as_secs(),
        "multipath session quota"
    );
}

// ---------------------------------------------------------------------------
// Frame codec
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Frame {
    pub(crate) kind: u8,
    pub(crate) flags: u8,
    pub(crate) ver: u8,
    pub(crate) offset: u64,
    pub(crate) lane_id: u32,
    pub(crate) payload: Bytes,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FrameError {
    PayloadTooLarge,
}

/// Decode one frame from the front of `buf`; returns `Ok(None)` when the
/// buffer does not yet hold a complete frame (header or payload).
pub(crate) fn decode_frame(buf: &mut BytesMut) -> Result<Option<Frame>, FrameError> {
    if buf.len() < FRAME_HEADER_LEN {
        return Ok(None);
    }
    let kind = buf[0];
    let flags = buf[1];
    let ver = buf[2];
    let length = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]) as usize;
    if length > MAX_MP_PAYLOAD {
        return Err(FrameError::PayloadTooLarge);
    }
    if buf.len() < FRAME_HEADER_LEN + length {
        return Ok(None);
    }
    let offset = be_u64(&buf[8..16]).unwrap_or(0);
    let lane_id = be_u32(&buf[16..20]).unwrap_or(0);
    let mut raw = buf.split_to(FRAME_HEADER_LEN + length);
    raw.advance(FRAME_HEADER_LEN);
    Ok(Some(Frame {
        kind,
        flags,
        ver,
        offset,
        lane_id,
        payload: raw.freeze(),
    }))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn encode_frame(
    kind: u8,
    flags: u8,
    offset: u64,
    lane_id: u32,
    payload: &[u8],
) -> Bytes {
    let mut out = BytesMut::with_capacity(FRAME_HEADER_LEN + payload.len());
    out.put_u8(kind);
    out.put_u8(flags);
    out.put_u8(MP_VERSION);
    out.put_u8(0);
    out.put_u32(payload.len() as u32);
    out.put_u64(offset);
    out.put_u32(lane_id);
    out.put_slice(payload);
    out.freeze()
}

pub(crate) fn encode_accept(
    conn_id: &[u8; 16],
    lane_id: u32,
    ver: u8,
    recv_window: u32,
    max_payload: u32,
) -> Bytes {
    let mut payload = BytesMut::with_capacity(31);
    payload.put_slice(conn_id);
    payload.put_u32(lane_id);
    payload.put_u8(ver);
    payload.put_u16(0); // flags
    payload.put_u32(recv_window);
    payload.put_u32(max_payload);
    encode_frame(FT_ACCEPT, 0, 0, 0, &payload)
}

pub(crate) fn encode_reject(conn_id: &[u8; 16], code: u16, detail: &str) -> Bytes {
    let detail_bytes = detail.as_bytes();
    let detail_len = usize::from(u16::try_from(detail_bytes.len()).unwrap_or(0));
    let mut payload = BytesMut::with_capacity(20 + detail_len);
    payload.put_slice(conn_id);
    payload.put_u16(code);
    payload.put_u16(detail_len as u16);
    payload.put_slice(&detail_bytes[..detail_len]);
    encode_frame(FT_REJECT, 0, 0, 0, &payload)
}

pub(crate) fn encode_data(offset: u64, flags: u8, lane_id: u32, payload: &[u8]) -> Bytes {
    encode_frame(FT_DATA, flags, offset, lane_id, payload)
}

pub(crate) fn encode_ack(ack_offset: u64, window: u32) -> Bytes {
    let mut payload = BytesMut::with_capacity(12);
    payload.put_u64(ack_offset);
    payload.put_u32(window);
    encode_frame(FT_ACK, 0, 0, 0, &payload)
}

#[allow(dead_code)]
pub(crate) fn encode_ping(nonce: u64) -> Bytes {
    let mut payload = BytesMut::with_capacity(8);
    payload.put_u64(nonce);
    encode_frame(FT_PING, 0, 0, 0, &payload)
}

pub(crate) fn encode_pong(nonce: u64) -> Bytes {
    let mut payload = BytesMut::with_capacity(8);
    payload.put_u64(nonce);
    encode_frame(FT_PONG, 0, 0, 0, &payload)
}

pub(crate) fn encode_rst(code: u16) -> Bytes {
    let mut payload = BytesMut::with_capacity(2);
    payload.put_u16(code);
    encode_frame(FT_RST, 0, 0, 0, &payload)
}

fn reject_detail(code: u16) -> &'static str {
    match code {
        REJECT_UNSUPPORTED_VERSION => "unsupported version",
        REJECT_TARGET_MISMATCH => "target mismatch",
        REJECT_UNKNOWN_SESSION => "unknown session",
        REJECT_QUOTA => "quota limit",
        REJECT_OWNER_MISMATCH => "owner mismatch",
        _ => "rejected",
    }
}

fn be_u16(bytes: &[u8]) -> Option<u16> {
    Some(u16::from_be_bytes(bytes.get(..2)?.try_into().ok()?))
}

fn be_u32(bytes: &[u8]) -> Option<u32> {
    Some(u32::from_be_bytes(bytes.get(..4)?.try_into().ok()?))
}

fn be_u64(bytes: &[u8]) -> Option<u64> {
    Some(u64::from_be_bytes(bytes.get(..8)?.try_into().ok()?))
}

// ---------------------------------------------------------------------------
// Target identity / target_hash
// ---------------------------------------------------------------------------

/// Domain-separated SHA-256 of the VLESS target (contract appendix A).
pub(crate) const TARGET_HASH_CONTEXT: &[u8] = b"mclash-mp-target-v1\0";

/// Canonical target key: `addr_type(1) || addr_bytes || port(u16 BE)`.
/// `addr_type`/`addr_bytes` follow the VLESS request header encoding:
/// 1 = IPv4 (4B), 2 = domain (1B length prefix + raw bytes), 3 = IPv6 (16B).
pub(crate) fn target_key(address: &TargetAddress, port: u16) -> Vec<u8> {
    let mut key = Vec::with_capacity(20);
    match address {
        TargetAddress::Ip(IpAddr::V4(v4)) => {
            key.push(1);
            key.extend_from_slice(&v4.octets());
        }
        TargetAddress::Domain(domain) => {
            let bytes = domain.as_bytes();
            let len = u8::try_from(bytes.len()).unwrap_or(0);
            key.push(2);
            key.push(len);
            key.extend_from_slice(bytes);
        }
        TargetAddress::Ip(IpAddr::V6(v6)) => {
            key.push(3);
            key.extend_from_slice(&v6.octets());
        }
    }
    key.extend_from_slice(&port.to_be_bytes());
    key
}

/// `SHA256("mclash-mp-target-v1\0" || target_key)[0..8]`.
pub(crate) fn target_hash(address: &TargetAddress, port: u16) -> [u8; 8] {
    let key = target_key(address, port);
    let mut hasher = Sha256::new();
    hasher.update(TARGET_HASH_CONTEXT);
    hasher.update(&key);
    let digest = hasher.finalize();
    let mut out = [0u8; 8];
    out.copy_from_slice(&digest[..8]);
    out
}

/// First 4 bytes of `conn_id` as hex for log lines.
fn conn_prefix(conn_id: &[u8; 16]) -> String {
    hex::encode(&conn_id[..4])
}

// ---------------------------------------------------------------------------
// Lane entry points
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub(crate) struct LaneParams {
    pub(crate) uuid: Uuid,
    pub(crate) user: UserEntry,
    pub(crate) address: TargetAddress,
    pub(crate) port: u16,
    pub(crate) bucket: Option<Arc<RateBucket>>,
    pub(crate) token: CancellationToken,
}

enum FrameRead {
    Frame(Frame),
    Eof,
    ProtocolError,
}

async fn read_next_frame<R: AsyncRead + Unpin>(reader: &mut R, buf: &mut BytesMut) -> FrameRead {
    loop {
        match decode_frame(buf) {
            Ok(Some(frame)) => return FrameRead::Frame(frame),
            Ok(None) => {}
            Err(_) => return FrameRead::ProtocolError,
        }
        match reader.read_buf(buf).await {
            Ok(0) | Err(_) => return FrameRead::Eof,
            Ok(_) => {}
        }
    }
}

/// Write the 2-byte VLESS response header plus the first frame and flush.
async fn respond<W: AsyncWrite + Unpin>(writer: &mut W, frame: &Bytes) -> std::io::Result<()> {
    writer.write_all(&[0u8, 0u8]).await?;
    writer.write_all(frame).await?;
    writer.flush().await
}

async fn send_reject<W: AsyncWrite + Unpin>(
    writer: &mut W,
    manager: &MultipathManager,
    conn_id: &[u8; 16],
    code: u16,
) -> std::io::Result<()> {
    manager.stats.inc_reject(code);
    respond(writer, &encode_reject(conn_id, code, reject_detail(code))).await
}

/// Handle one VLESS command-3 lane: expects HELLO (primary lane) or JOIN first,
/// then runs the lane frame loop until the lane or session ends.
pub(crate) async fn serve_lane<S>(
    mut reader: ReadHalf<S>,
    mut writer: WriteHalf<S>,
    context: &Arc<VlessContext>,
    params: LaneParams,
) -> anyhow::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let handshake_timeout =
        Duration::from_secs(context.runtime.vless_handshake_timeout_secs.max(1));
    let mut buf = BytesMut::with_capacity(FRAME_HEADER_LEN + MAX_MP_PAYLOAD);
    let Ok(outcome) = timeout(handshake_timeout, read_next_frame(&mut reader, &mut buf)).await
    else {
        return Err(anyhow::anyhow!("multipath first frame timeout"));
    };
    let frame = match outcome {
        FrameRead::Frame(frame) => frame,
        FrameRead::Eof => return Ok(()),
        FrameRead::ProtocolError => {
            let _ = respond(&mut writer, &encode_rst(RST_PROTOCOL_ERROR)).await;
            return Ok(());
        }
    };
    if frame.ver != MP_VERSION {
        let _ = respond(&mut writer, &encode_rst(RST_PROTOCOL_ERROR)).await;
        return Ok(());
    }
    match frame.kind {
        FT_HELLO => serve_hello_lane(reader, writer, buf, frame, context, params).await,
        FT_JOIN => serve_join_lane(reader, writer, buf, frame, context, params).await,
        _ => {
            let _ = respond(&mut writer, &encode_rst(RST_PROTOCOL_ERROR)).await;
            Ok(())
        }
    }
}

struct HelloFrame {
    conn_id: [u8; 16],
    min_ver: u8,
    max_ver: u8,
    recv_window: u32,
    max_payload: u32,
    target_hash: [u8; 8],
}

fn parse_hello(payload: &[u8]) -> Option<HelloFrame> {
    if payload.len() != 36 {
        return None;
    }
    let conn_id: [u8; 16] = payload.get(..16)?.try_into().ok()?;
    let min_ver = *payload.get(16)?;
    let max_ver = *payload.get(17)?;
    let recv_window = be_u32(payload.get(20..24)?)?;
    let max_payload = be_u32(payload.get(24..28)?)?;
    let target_hash: [u8; 8] = payload.get(28..36)?.try_into().ok()?;
    Some(HelloFrame {
        conn_id,
        min_ver,
        max_ver,
        recv_window,
        max_payload,
        target_hash,
    })
}

struct JoinFrame {
    conn_id: [u8; 16],
    lane_id: u32,
}

fn parse_join(payload: &[u8]) -> Option<JoinFrame> {
    if payload.len() != 26 {
        return None;
    }
    let conn_id: [u8; 16] = payload.get(0..16)?.try_into().ok()?;
    let lane_id = be_u32(payload.get(16..20)?)?;
    Some(JoinFrame { conn_id, lane_id })
}

async fn serve_hello_lane<S>(
    reader: ReadHalf<S>,
    mut writer: WriteHalf<S>,
    leftover: BytesMut,
    frame: Frame,
    context: &Arc<VlessContext>,
    params: LaneParams,
) -> anyhow::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let manager = Arc::clone(&context.state.multipath);
    let Some(hello) = parse_hello(&frame.payload) else {
        let _ = respond(&mut writer, &encode_rst(RST_PROTOCOL_ERROR)).await;
        return Ok(());
    };
    if hello.min_ver > MP_VERSION || hello.max_ver < MP_VERSION {
        let _ = send_reject(
            &mut writer,
            manager.as_ref(),
            &hello.conn_id,
            REJECT_UNSUPPORTED_VERSION,
        )
        .await;
        return Ok(());
    }
    if hello.max_payload == 0 || hello.max_payload as usize > MAX_MP_PAYLOAD {
        let _ = send_reject(
            &mut writer,
            manager.as_ref(),
            &hello.conn_id,
            REJECT_UNSUPPORTED_VERSION,
        )
        .await;
        return Ok(());
    }
    if hello.target_hash != target_hash(&params.address, params.port) {
        let _ = send_reject(
            &mut writer,
            manager.as_ref(),
            &hello.conn_id,
            REJECT_TARGET_MISMATCH,
        )
        .await;
        return Ok(());
    }
    let key = target_key(&params.address, params.port);
    let (tx, rx) = mpsc::channel::<SessionMsg>(ACTOR_QUEUE);
    if let Err(code) = manager.reserve_session(&hello.conn_id, params.uuid, key.clone(), tx.clone())
    {
        // reserve_session already counted the reject.
        let _ = respond(
            &mut writer,
            &encode_reject(&hello.conn_id, code, reject_detail(code)),
        )
        .await;
        return Ok(());
    }
    let target = match open_target_connection(&params.address, params.port, context.as_ref()).await
    {
        Ok(stream) => stream,
        Err(error) => {
            debug!(
                conn_id = %conn_prefix(&hello.conn_id),
                %error,
                "multipath target connect failed; closing primary lane"
            );
            manager.remove_session(&hello.conn_id, &tx);
            return Ok(());
        }
    };

    let lane_kill = params.token.child_token();
    let (lane_out_tx, lane_out_rx) = mpsc::channel::<Bytes>(LANE_OUT_QUEUE);
    let client_window_cap = u64::from(hello.recv_window.clamp(1, MAX_RECV_WINDOW));
    let server_send_payload = hello.max_payload.min(DEFAULT_DATA_PAYLOAD) as usize;
    let init = SessionInit {
        conn_id: hello.conn_id,
        owner: params.uuid,
        uid: params.user.uid,
        target_key: key,
        manager: Arc::clone(&manager),
        self_tx: tx.clone(),
        bucket: params.bucket.clone(),
        storage: context.state.counters.storage(params.uuid),
        cancel: context.cancel.clone(),
        client_window_cap,
        server_send_payload,
        lane0_tx: lane_out_tx,
        lane0_kill: lane_kill.clone(),
    };
    let actor = SessionActor::new(init);
    tokio::spawn(run_session(actor, rx, target));
    manager.mark_ready(&hello.conn_id);

    let accept = encode_accept(
        &hello.conn_id,
        0,
        MP_VERSION,
        MAX_RECV_WINDOW,
        DEFAULT_DATA_PAYLOAD,
    );
    if let Err(error) = respond(&mut writer, &accept).await {
        let _ = tx.send(SessionMsg::LaneClosed { lane: 0 }).await;
        return Err(error.into());
    }
    let writer_task = tokio::spawn(lane_writer(writer, lane_out_rx, lane_kill.clone()));
    let read_result = lane_reader(reader, 0, tx, leftover, lane_kill).await;
    let _ = writer_task.await;
    read_result
}

async fn serve_join_lane<S>(
    reader: ReadHalf<S>,
    mut writer: WriteHalf<S>,
    leftover: BytesMut,
    frame: Frame,
    context: &Arc<VlessContext>,
    params: LaneParams,
) -> anyhow::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let manager = Arc::clone(&context.state.multipath);
    let Some(join) = parse_join(&frame.payload) else {
        let _ = respond(&mut writer, &encode_rst(RST_PROTOCOL_ERROR)).await;
        return Ok(());
    };
    let key = target_key(&params.address, params.port);
    let session_tx = match manager.lookup_join(&join.conn_id, params.uuid, &key) {
        JoinLookup::Unknown => {
            let _ = send_reject(
                &mut writer,
                manager.as_ref(),
                &join.conn_id,
                REJECT_UNKNOWN_SESSION,
            )
            .await;
            return Ok(());
        }
        JoinLookup::OwnerMismatch => {
            let _ = send_reject(
                &mut writer,
                manager.as_ref(),
                &join.conn_id,
                REJECT_OWNER_MISMATCH,
            )
            .await;
            return Ok(());
        }
        JoinLookup::Ready(tx) => tx,
    };
    let lane_kill = params.token.child_token();
    let (lane_out_tx, lane_out_rx) = mpsc::channel::<Bytes>(LANE_OUT_QUEUE);
    let (reply_tx, reply_rx) = oneshot::channel::<JoinReply>();
    let join_msg = SessionMsg::Join {
        lane_id: join.lane_id,
        out_tx: lane_out_tx,
        kill: lane_kill.clone(),
        reply: reply_tx,
    };
    if session_tx.send(join_msg).await.is_err() {
        let _ = send_reject(
            &mut writer,
            manager.as_ref(),
            &join.conn_id,
            REJECT_UNKNOWN_SESSION,
        )
        .await;
        return Ok(());
    }
    let Ok(Ok(reply)) = timeout(JOIN_REPLY_TIMEOUT, reply_rx).await else {
        let _ = send_reject(
            &mut writer,
            manager.as_ref(),
            &join.conn_id,
            REJECT_UNKNOWN_SESSION,
        )
        .await;
        return Ok(());
    };
    match reply {
        JoinReply::Accepted => {
            let accept = encode_accept(
                &join.conn_id,
                join.lane_id,
                MP_VERSION,
                MAX_RECV_WINDOW,
                DEFAULT_DATA_PAYLOAD,
            );
            if let Err(error) = respond(&mut writer, &accept).await {
                let _ = session_tx
                    .send(SessionMsg::LaneClosed { lane: join.lane_id })
                    .await;
                return Err(error.into());
            }
            let writer_task = tokio::spawn(lane_writer(writer, lane_out_rx, lane_kill.clone()));
            let read_result =
                lane_reader(reader, join.lane_id, session_tx, leftover, lane_kill).await;
            let _ = writer_task.await;
            read_result
        }
        JoinReply::Reject(code) => {
            // Actor-side reject already counted by the actor.
            let _ = respond(
                &mut writer,
                &encode_reject(&join.conn_id, code, reject_detail(code)),
            )
            .await;
            Ok(())
        }
        JoinReply::Rst(code) => {
            let _ = respond(&mut writer, &encode_rst(code)).await;
            Ok(())
        }
    }
}

async fn lane_reader<R: AsyncRead + Unpin>(
    mut reader: R,
    lane: u32,
    tx: mpsc::Sender<SessionMsg>,
    mut buf: BytesMut,
    kill: CancellationToken,
) -> anyhow::Result<()> {
    loop {
        loop {
            match decode_frame(&mut buf) {
                Ok(Some(frame)) => {
                    if tx.send(SessionMsg::Frame { lane, frame }).await.is_err() {
                        return Ok(());
                    }
                }
                Ok(None) => break,
                Err(_) => {
                    let _ = tx.send(SessionMsg::ProtocolError { lane }).await;
                    return Ok(());
                }
            }
        }
        tokio::select! {
            biased;
            () = kill.cancelled() => break,
            res = reader.read_buf(&mut buf) => match res {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
        }
    }
    let _ = timeout(
        Duration::from_millis(500),
        tx.send(SessionMsg::LaneClosed { lane }),
    )
    .await;
    Ok(())
}

async fn lane_writer<W: AsyncWrite + Unpin>(
    mut writer: W,
    mut out_rx: mpsc::Receiver<Bytes>,
    kill: CancellationToken,
) {
    loop {
        tokio::select! {
            biased;
            () = kill.cancelled() => {
                // Flush frames the actor queued just before closing the lane
                // (for example a final RST), then shut the write half down.
                let mut budget = LANE_OUT_QUEUE;
                while budget > 0 {
                    let Ok(frame) = out_rx.try_recv() else { break; };
                    budget -= 1;
                    if writer.write_all(&frame).await.is_err() {
                        break;
                    }
                }
                break;
            }
            frame = out_rx.recv() => match frame {
                Some(frame) => {
                    if writer.write_all(&frame).await.is_err() {
                        break;
                    }
                }
                None => break,
            }
        }
    }
    let _ = writer.flush().await;
    let _ = writer.shutdown().await;
}

// ---------------------------------------------------------------------------
// Session actor
// ---------------------------------------------------------------------------

enum SessionMsg {
    Frame {
        lane: u32,
        frame: Frame,
    },
    LaneClosed {
        lane: u32,
    },
    ProtocolError {
        lane: u32,
    },
    Join {
        lane_id: u32,
        out_tx: mpsc::Sender<Bytes>,
        kill: CancellationToken,
        reply: oneshot::Sender<JoinReply>,
    },
}

enum JoinReply {
    Accepted,
    Reject(u16),
    Rst(u16),
}

struct SessionInit {
    conn_id: [u8; 16],
    owner: Uuid,
    uid: i32,
    target_key: Vec<u8>,
    manager: Arc<MultipathManager>,
    self_tx: mpsc::Sender<SessionMsg>,
    bucket: Option<Arc<RateBucket>>,
    storage: Arc<TrafficStorage>,
    cancel: CancellationToken,
    client_window_cap: u64,
    server_send_payload: usize,
    lane0_tx: mpsc::Sender<Bytes>,
    lane0_kill: CancellationToken,
}

struct LaneState {
    tx: mpsc::Sender<Bytes>,
    kill: CancellationToken,
    in_flight: usize,
}

struct OutSegment {
    offset: u64,
    data: Bytes,
    lane: Option<u32>,
    sent_at: Option<Instant>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CloseReason {
    Clean,
    ClientRst,
    ProtocolError,
    InternalError,
    Timeout,
    Cancelled,
}

impl CloseReason {
    fn rst_code(self) -> Option<u16> {
        match self {
            Self::Clean | Self::ClientRst | Self::Cancelled => None,
            Self::ProtocolError => Some(RST_PROTOCOL_ERROR),
            Self::InternalError => Some(RST_INTERNAL_ERROR),
            Self::Timeout => Some(RST_TIMEOUT),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Clean => "complete",
            Self::ClientRst => "client_rst",
            Self::ProtocolError => "protocol_error",
            Self::InternalError => "internal_error",
            Self::Timeout => "timeout",
            Self::Cancelled => "cancelled",
        }
    }
}

struct SessionActor {
    conn_id: [u8; 16],
    uid: i32,
    #[allow(dead_code)]
    owner: Uuid,
    #[allow(dead_code)]
    target_key: Vec<u8>,
    manager: Arc<MultipathManager>,
    limits: MultipathLimits,
    self_tx: mpsc::Sender<SessionMsg>,
    bucket: Option<Arc<RateBucket>>,
    storage: Arc<TrafficStorage>,
    cancel: CancellationToken,
    // Recv side: client -> target
    recv_window: u32,
    deliver_offset: u64,
    recv_segments: BTreeMap<u64, Bytes>,
    recv_buffered: usize,
    to_target: VecDeque<Bytes>,
    to_target_bytes: usize,
    client_fin_offset: Option<u64>,
    client_fin_reached: bool,
    target_wr_shutdown: bool,
    // Send side: target -> client
    client_window_cap: u64,
    client_window: u64,
    server_send_payload: usize,
    send_next: u64,
    ack_offset: u64,
    segments: VecDeque<OutSegment>,
    retrans_bytes: usize,
    rto: Duration,
    /// Start of the current retransmission timer: reset whenever an ACK
    /// advances `ack_offset` or fresh data is sent while nothing was in flight.
    /// Retransmission is gated on time since this anchor rather than each
    /// segment's own `sent_at`, so a pipelined sender whose ACKs keep flowing
    /// at less than one RTO per in-flight window does not spuriously retransmit.
    rto_anchor: Instant,
    server_fin_offset: Option<u64>,
    server_fin_sent_at: Option<Instant>,
    server_fin_acked: bool,
    target_eof: bool,
    // Lanes / timers
    lanes: HashMap<u32, LaneState>,
    lanes_empty_since: Option<Instant>,
    /// Last protocol/local-progress instant checked against
    /// `progress_timeout`. Inbound DATA/ACK frames refresh it (contract §4.5),
    /// and so do fresh target data and target EOF: an idle session does not
    /// run the stall clock, so its stale value would otherwise fail the stall
    /// check the moment new local work turns `stalled()` true.
    last_progress: Instant,
    half_closed_since: Option<Instant>,
    need_ack: bool,
    total_up: u64,
    total_down: u64,
    close_reason: Option<CloseReason>,
}

impl SessionActor {
    fn new(init: SessionInit) -> Self {
        let SessionInit {
            conn_id,
            owner,
            uid,
            target_key,
            manager,
            self_tx,
            bucket,
            storage,
            cancel,
            client_window_cap,
            server_send_payload,
            lane0_tx,
            lane0_kill,
        } = init;
        let limits = manager.limits;
        let now = Instant::now();
        let mut lanes = HashMap::new();
        lanes.insert(
            0,
            LaneState {
                tx: lane0_tx,
                kill: lane0_kill,
                in_flight: 0,
            },
        );
        manager
            .stats
            .sessions_active
            .fetch_add(1, Ordering::Relaxed);
        manager.stats.lanes_active.fetch_add(1, Ordering::Relaxed);
        manager.stats.hello_ok.fetch_add(1, Ordering::Relaxed);
        info!(
            conn_id = %conn_prefix(&conn_id),
            user = uid,
            client_window = client_window_cap,
            "multipath session started"
        );
        Self {
            conn_id,
            uid,
            owner,
            target_key,
            manager,
            limits,
            self_tx,
            bucket,
            storage,
            cancel,
            recv_window: limits.recv_window,
            deliver_offset: 0,
            recv_segments: BTreeMap::new(),
            recv_buffered: 0,
            to_target: VecDeque::new(),
            to_target_bytes: 0,
            client_fin_offset: None,
            client_fin_reached: false,
            target_wr_shutdown: false,
            client_window_cap,
            client_window: client_window_cap,
            server_send_payload,
            send_next: 0,
            ack_offset: 0,
            segments: VecDeque::new(),
            retrans_bytes: 0,
            rto: limits.rto_initial,
            rto_anchor: now,
            server_fin_offset: None,
            server_fin_sent_at: None,
            server_fin_acked: false,
            target_eof: false,
            lanes,
            lanes_empty_since: None,
            last_progress: now,
            half_closed_since: None,
            need_ack: false,
            total_up: 0,
            total_down: 0,
            close_reason: None,
        }
    }

    fn mark_half_closed(&mut self, now: Instant) {
        if self.half_closed_since.is_none() {
            self.half_closed_since = Some(now);
        }
    }

    /// While half-closed, friendlier progress in the remaining direction
    /// (inbound DATA accepted, or ACK advancing the outbound stream) pushes
    /// the 120 s half-close TTL forward. Contract §4.4's TTL is a fallback
    /// for a half-closed session that makes no progress; it must not cut off
    /// a long one-way transfer still flowing after the first FIN.
    fn refresh_half_close_progress(&mut self, now: Instant) {
        if self.half_closed_since.is_some() {
            self.half_closed_since = Some(now);
        }
    }

    /// Credit advertised in ACK: window minus buffered reassembly bytes and
    /// bytes already queued for (but not yet written to) the target TCP.
    fn ack_window(&self) -> u32 {
        let buffered = self.recv_buffered.saturating_add(self.to_target_bytes);
        let window = (self.recv_window as usize).saturating_sub(buffered);
        u32::try_from(window).unwrap_or(0)
    }

    fn max_read_len(&self) -> usize {
        if self.target_eof || self.lanes.is_empty() || self.close_reason.is_some() {
            return 0;
        }
        let inflight = self.send_next.saturating_sub(self.ack_offset);
        let allowed_inflight = self.client_window.min(self.client_window_cap);
        let window_room = allowed_inflight.saturating_sub(inflight);
        let retrans_room = self.limits.retrans_limit.saturating_sub(self.retrans_bytes) as u64;
        let cap = window_room
            .min(retrans_room)
            .min(self.server_send_payload as u64)
            .min(u64::from(self.limits.recv_window));
        usize::try_from(cap).unwrap_or(0).min(READ_CHUNK)
    }

    fn session_complete(&self) -> bool {
        let Some(client_fin) = self.client_fin_offset else {
            return false;
        };
        self.client_fin_reached
            && self.target_wr_shutdown
            && self.target_eof
            && self.server_fin_offset == Some(self.send_next)
            && self.server_fin_acked
            && self.ack_offset == self.send_next
            && self.deliver_offset == client_fin
            && self.segments.is_empty()
    }

    /// True when there is data or a FIN awaiting delivery/acknowledgement.
    fn stalled(&self) -> bool {
        !self.segments.is_empty()
            || !self.recv_segments.is_empty()
            || self.to_target_bytes > 0
            || (self.server_fin_offset.is_some() && !self.server_fin_acked)
    }

    /// True when the session has no in-flight unacknowledged data, no
    /// out-of-order reassembly gap, no pending target bytes and no FIN
    /// half-close. Such a session may be reclaimed after the shorter
    /// `last_lane_idle_ttl` once its last lane closes (contract §4.5).
    fn idle_empty(&self) -> bool {
        !self.stalled() && self.client_fin_offset.is_none() && self.half_closed_since.is_none()
    }

    fn protocol_error(&mut self, _lane: u32) -> bool {
        if self.close_reason.is_none() {
            self.close_reason = Some(CloseReason::ProtocolError);
        }
        false
    }

    /// Send a DATA frame on the least loaded lane with queue capacity.
    fn try_send_data(&mut self, offset: u64, flags: u8, payload: &[u8]) -> Option<u32> {
        if self.lanes.is_empty() {
            return None;
        }
        let len = payload.len();
        let lane_count = self.lanes.len() as u64;
        let per_lane_limit = (self.client_window_cap / lane_count).max(len as u64).max(1);
        let mut ids: Vec<u32> = self.lanes.keys().copied().collect();
        ids.sort_by_key(|id| (self.lanes.get(id).map_or(0, |lane| lane.in_flight), *id));
        let mut frame: Option<Bytes> = None;
        let mut send_on = |this: &mut Self, id: u32| -> bool {
            let Some(lane) = this.lanes.get(&id) else {
                return false;
            };
            let bytes = frame
                .get_or_insert_with(|| encode_data(offset, flags, 0, payload))
                .clone();
            if lane.tx.try_send(bytes).is_ok() {
                if let Some(lane) = this.lanes.get_mut(&id) {
                    lane.in_flight += len;
                }
                true
            } else {
                false
            }
        };
        for &id in &ids {
            if (self.lanes.get(&id).map_or(0, |lane| lane.in_flight) as u64) + len as u64
                <= per_lane_limit
                && send_on(self, id)
            {
                return Some(id);
            }
        }
        ids.into_iter().find(|&id| send_on(self, id))
    }

    fn send_ack_now(&mut self) {
        let ack = encode_ack(self.deliver_offset, self.ack_window());
        let mut ids: Vec<u32> = self.lanes.keys().copied().collect();
        ids.sort_by_key(|id| (self.lanes.get(id).map_or(0, |lane| lane.in_flight), *id));
        for id in ids {
            if let Some(lane) = self.lanes.get(&id)
                && lane.tx.try_send(ack.clone()).is_ok()
            {
                self.need_ack = false;
                return;
            }
        }
    }

    fn flush_outbound(&mut self, now: Instant) {
        if self.close_reason.is_some() {
            return;
        }
        // If nothing was in flight, start a fresh retransmission timer on
        // the first fresh DATA frame sent now (standard idle RTO behavior).
        let was_in_flight = self.segments.iter().any(|seg| seg.sent_at.is_some());
        let mut sent_fresh = false;
        // Segments never sent, or whose lane went away.
        for idx in 0..self.segments.len() {
            if self.segments[idx].lane.is_some() {
                continue;
            }
            let offset = self.segments[idx].offset;
            let data = self.segments[idx].data.clone();
            match self.try_send_data(offset, 0, &data) {
                Some(lane) => {
                    self.segments[idx].lane = Some(lane);
                    self.segments[idx].sent_at = Some(now);
                    sent_fresh = true;
                }
                None => break,
            }
        }
        if sent_fresh && !was_in_flight {
            self.rto_anchor = now;
            self.rto = self.limits.rto_initial;
        }
        // First transmission of FIN once the target reached EOF and every data
        // segment has been sent at least once.
        if self.server_fin_offset.is_none()
            && self.target_eof
            && self.segments.iter().all(|seg| seg.lane.is_some())
        {
            let offset = self.send_next;
            if self.try_send_data(offset, DATA_FLAG_FIN, &[]).is_some() {
                self.server_fin_offset = Some(offset);
                self.server_fin_sent_at = Some(now);
                self.mark_half_closed(now);
            }
        }
        // Re-send FIN when its lane vanished without an ACK covering it.
        if let Some(offset) = self.server_fin_offset
            && !self.server_fin_acked
            && self.server_fin_sent_at.is_none()
            && self.try_send_data(offset, DATA_FLAG_FIN, &[]).is_some()
        {
            self.server_fin_sent_at = Some(now);
        }
        if self.need_ack {
            self.send_ack_now();
        }
    }

    /// Handle timers and retransmission; returns `true` when the session
    /// should close.
    fn check_timers(&mut self, now: Instant) -> bool {
        if self.close_reason.is_some() {
            return true;
        }
        if self.lanes.is_empty() {
            let since = *self.lanes_empty_since.get_or_insert(now);
            let ttl = if self.idle_empty() {
                self.limits.last_lane_idle_ttl
            } else {
                self.limits.last_lane_ttl
            };
            if now.duration_since(since) >= ttl {
                self.close_reason = Some(CloseReason::Timeout);
                return true;
            }
        } else {
            self.lanes_empty_since = None;
            // Cumulative retransmission timer: fires only when no ACK has
            // advanced `ack_offset` for a full RTO. On expiry, retransmit only
            // the oldest unacknowledged segment (cumulative ACK means it is the
            // one blocking progress), then back off. Retransmitting every
            // in-flight segment would amplify traffic under slow ACK progress.
            let oldest = self.segments.iter().position(|seg| seg.sent_at.is_some());
            if let Some(idx) = oldest
                && now.duration_since(self.rto_anchor) >= self.rto
            {
                let offset = self.segments[idx].offset;
                let data = self.segments[idx].data.clone();
                let old_lane = self.segments[idx].lane;
                if let Some(new_lane) = self.try_send_data(offset, 0, &data) {
                    if let Some(old) = old_lane
                        && old != new_lane
                        && let Some(lane) = self.lanes.get_mut(&old)
                    {
                        lane.in_flight = lane.in_flight.saturating_sub(data.len());
                    }
                    self.segments[idx].lane = Some(new_lane);
                    self.segments[idx].sent_at = Some(now);
                    self.manager
                        .stats
                        .retransmits
                        .fetch_add(1, Ordering::Relaxed);
                    self.rto_anchor = now;
                    self.rto = (self.rto * 2).min(self.limits.rto_max);
                }
            }
            if let Some(offset) = self.server_fin_offset
                && !self.server_fin_acked
                && self
                    .server_fin_sent_at
                    .is_some_and(|sent| now.duration_since(sent) >= self.rto)
                && self.try_send_data(offset, DATA_FLAG_FIN, &[]).is_some()
            {
                self.server_fin_sent_at = Some(now);
                self.manager
                    .stats
                    .retransmits
                    .fetch_add(1, Ordering::Relaxed);
            }
        }
        if self.stalled() && now.duration_since(self.last_progress) >= self.limits.progress_timeout
        {
            self.close_reason = Some(CloseReason::Timeout);
            return true;
        }
        if let Some(since) = self.half_closed_since
            && now.duration_since(since) >= self.limits.half_close_ttl
        {
            self.close_reason = Some(CloseReason::Timeout);
            return true;
        }
        false
    }

    fn next_deadline(&self, now: Instant) -> Instant {
        let mut deadline = now + Duration::from_secs(1);
        let mut tighten = |candidate: Instant| {
            if candidate < deadline {
                deadline = candidate;
            }
        };
        let retry = now + RETRY_DELAY;
        if self.lanes.is_empty() {
            if let Some(since) = self.lanes_empty_since {
                let ttl = if self.idle_empty() {
                    self.limits.last_lane_idle_ttl
                } else {
                    self.limits.last_lane_ttl
                };
                tighten(since + ttl);
            }
        } else {
            let mut has_unsent = false;
            for seg in &self.segments {
                if seg.sent_at.is_none() {
                    has_unsent = true;
                    break;
                }
            }
            if has_unsent {
                tighten(retry);
            } else if !self.segments.is_empty() {
                let due = self.rto_anchor + self.rto;
                tighten(if due <= now { retry } else { due });
            }
            if self.server_fin_offset.is_some() && !self.server_fin_acked {
                match self.server_fin_sent_at {
                    Some(sent_at) => {
                        let due = sent_at + self.rto;
                        tighten(if due <= now { retry } else { due });
                    }
                    None => tighten(retry),
                }
            }
            if self.need_ack {
                tighten(retry);
            }
        }
        if self.stalled() {
            tighten(self.last_progress + self.limits.progress_timeout);
        }
        if let Some(since) = self.half_closed_since {
            tighten(since + self.limits.half_close_ttl);
        }
        deadline
    }

    async fn handle_msg(&mut self, msg: SessionMsg, now: Instant) -> bool {
        match msg {
            SessionMsg::Frame { lane, frame } => self.handle_frame(lane, frame, now).await,
            SessionMsg::LaneClosed { lane } => {
                if let Some(state) = self.lanes.remove(&lane) {
                    state.kill.cancel();
                    let stats = &self.manager.stats;
                    stats.lanes_active.fetch_sub(1, Ordering::Relaxed);
                    stats.lanes_closed.fetch_add(1, Ordering::Relaxed);
                    debug!(
                        conn_id = %conn_prefix(&self.conn_id),
                        lane,
                        "multipath lane closed"
                    );
                    for seg in &mut self.segments {
                        if seg.lane == Some(lane) {
                            seg.lane = None;
                            seg.sent_at = None;
                        }
                    }
                    if self.lanes.is_empty() {
                        self.lanes_empty_since = Some(now);
                    }
                    if self.server_fin_offset.is_some() && !self.server_fin_acked {
                        self.server_fin_sent_at = None;
                    }
                }
                true
            }
            SessionMsg::ProtocolError { lane } => self.protocol_error(lane),
            SessionMsg::Join {
                lane_id,
                out_tx,
                kill,
                reply,
            } => self.handle_join(lane_id, out_tx, kill, reply),
        }
    }

    fn handle_join(
        &mut self,
        lane_id: u32,
        out_tx: mpsc::Sender<Bytes>,
        kill: CancellationToken,
        reply: oneshot::Sender<JoinReply>,
    ) -> bool {
        if self.close_reason.is_some() {
            let _ = reply.send(JoinReply::Reject(REJECT_UNKNOWN_SESSION));
            return true;
        }
        if self.lanes.len() >= self.limits.max_lanes {
            self.manager.stats.inc_reject(REJECT_QUOTA);
            let _ = reply.send(JoinReply::Reject(REJECT_QUOTA));
            return true;
        }
        if lane_id == 0 || self.lanes.contains_key(&lane_id) {
            self.manager.stats.inc_rst(RST_PROTOCOL_ERROR);
            let _ = reply.send(JoinReply::Rst(RST_PROTOCOL_ERROR));
            return true;
        }
        self.lanes.insert(
            lane_id,
            LaneState {
                tx: out_tx,
                kill,
                in_flight: 0,
            },
        );
        self.lanes_empty_since = None;
        let stats = &self.manager.stats;
        stats.lanes_active.fetch_add(1, Ordering::Relaxed);
        stats.join_ok.fetch_add(1, Ordering::Relaxed);
        debug!(
            conn_id = %conn_prefix(&self.conn_id),
            lane = lane_id,
            lanes = self.lanes.len(),
            "multipath lane joined"
        );
        let _ = reply.send(JoinReply::Accepted);
        true
    }

    async fn handle_frame(&mut self, lane: u32, frame: Frame, now: Instant) -> bool {
        match frame.kind {
            FT_DATA => self.handle_data(lane, frame, now).await,
            FT_ACK => self.handle_ack(lane, &frame, now),
            FT_PING => {
                if frame.payload.len() != 8 {
                    return self.protocol_error(lane);
                }
                let Some(nonce) = be_u64(&frame.payload) else {
                    return self.protocol_error(lane);
                };
                let pong = encode_pong(nonce);
                let sent = self
                    .lanes
                    .get(&lane)
                    .is_some_and(|l| l.tx.try_send(pong.clone()).is_ok());
                if !sent {
                    for target in self.lanes.values() {
                        if target.tx.try_send(pong.clone()).is_ok() {
                            break;
                        }
                    }
                }
                true
            }
            FT_PONG => frame.payload.len() == 8,
            FT_RST => {
                let code = be_u16(&frame.payload).unwrap_or(RST_NORMAL);
                self.manager.stats.inc_rst(code);
                if self.close_reason.is_none() {
                    self.close_reason = Some(CloseReason::ClientRst);
                }
                false
            }
            _ => self.protocol_error(lane),
        }
    }

    async fn handle_data(&mut self, lane: u32, frame: Frame, now: Instant) -> bool {
        let payload_len = frame.payload.len();
        if frame.flags & DATA_FLAG_FIN != 0 {
            if payload_len != 0 {
                return self.protocol_error(lane);
            }
            if let Some(previous) = self.client_fin_offset {
                if previous != frame.offset {
                    return self.protocol_error(lane);
                }
            } else {
                if frame.offset < self.deliver_offset {
                    return self.protocol_error(lane);
                }
                let buffered_beyond = self
                    .recv_segments
                    .iter()
                    .any(|(&start, data)| start + data.len() as u64 > frame.offset);
                if buffered_beyond {
                    return self.protocol_error(lane);
                }
                self.client_fin_offset = Some(frame.offset);
                self.mark_half_closed(now);
            }
            if Some(self.deliver_offset) == self.client_fin_offset {
                self.client_fin_reached = true;
            }
            self.last_progress = now;
            self.need_ack = true;
            return true;
        }
        if payload_len == 0 {
            self.last_progress = now;
            return true;
        }
        let Some(end) = frame.offset.checked_add(payload_len as u64) else {
            return self.protocol_error(lane);
        };
        if let Some(fin_offset) = self.client_fin_offset
            && end > fin_offset
        {
            return self.protocol_error(lane);
        }
        // Acceptance bound is the session receive window (contract §4.3
        // `[deliver_offset, deliver_offset + recv_window)`), NOT the
        // currently advertised `ack_window()`: out-of-order arrival shrinks
        // the advertised window while frames already in flight remain legal;
        // clipping them against the shrunk window would silently drop them
        // and force a retransmission round-trip for every head-of-line gap.
        // The reassembly buffer stays bounded by `recv_window` (4 MiB).
        let accept_end = self
            .deliver_offset
            .saturating_add(u64::from(self.recv_window));
        let clip_start = frame.offset.max(self.deliver_offset);
        let clip_end = end.min(accept_end);
        self.last_progress = now;
        if clip_start >= clip_end {
            self.manager
                .stats
                .data_dropped
                .fetch_add(1, Ordering::Relaxed);
            return true;
        }
        let from = (clip_start - frame.offset) as usize;
        let to = (clip_end - frame.offset) as usize;
        let piece = frame.payload.slice(from..to);
        self.insert_recv_segment(clip_start, piece);
        let delivered = self.drain_contiguous();
        self.refresh_half_close_progress(now);
        if delivered > 0 {
            if let Some(bucket) = self.bucket.as_ref() {
                bucket.acquire(delivered).await;
            }
            self.storage
                .up
                .fetch_add(delivered as u64, Ordering::Relaxed);
            self.total_up += delivered as u64;
        }
        self.need_ack = true;
        true
    }

    fn insert_recv_segment(&mut self, start: u64, data: Bytes) {
        if data.is_empty() {
            return;
        }
        let end = start + data.len() as u64;
        let mut pos = start;
        while pos < end {
            let covered_end =
                self.recv_segments
                    .range(..=pos)
                    .next_back()
                    .and_then(|(&seg_start, seg)| {
                        let seg_end = seg_start + seg.len() as u64;
                        (seg_end > pos).then_some(seg_end)
                    });
            if let Some(covered_end) = covered_end {
                pos = covered_end;
                continue;
            }
            let next_start = self
                .recv_segments
                .range(pos..)
                .next()
                .map_or(end, |(&key, _)| key);
            let chunk_end = next_start.min(end);
            if chunk_end <= pos {
                break;
            }
            if self.recv_segments.len() >= MAX_RECV_FRAGMENTS {
                self.manager
                    .stats
                    .data_dropped
                    .fetch_add(1, Ordering::Relaxed);
                break;
            }
            let from = (pos - start) as usize;
            let to = (chunk_end - start) as usize;
            self.recv_segments.insert(pos, data.slice(from..to));
            self.recv_buffered += to - from;
            pos = chunk_end;
        }
    }

    fn drain_contiguous(&mut self) -> usize {
        let mut delivered = 0usize;
        while let Some(seg) = self.recv_segments.remove(&self.deliver_offset) {
            let len = seg.len();
            if len == 0 {
                continue;
            }
            self.deliver_offset += len as u64;
            self.recv_buffered = self.recv_buffered.saturating_sub(len);
            self.to_target_bytes += len;
            self.to_target.push_back(seg);
            delivered += len;
        }
        if delivered > 0 {
            self.need_ack = true;
            if Some(self.deliver_offset) == self.client_fin_offset {
                self.client_fin_reached = true;
            }
        }
        delivered
    }

    fn handle_ack(&mut self, lane: u32, frame: &Frame, now: Instant) -> bool {
        if frame.payload.len() != 12 {
            return self.protocol_error(lane);
        }
        let Some(ack) = be_u64(&frame.payload[..8]) else {
            return self.protocol_error(lane);
        };
        let Some(window) = be_u32(&frame.payload[8..12]) else {
            return self.protocol_error(lane);
        };
        if ack > self.send_next {
            return self.protocol_error(lane);
        }
        self.last_progress = now;
        self.client_window = u64::from(window).min(self.client_window_cap);
        if ack < self.ack_offset {
            return true;
        }
        if ack > self.ack_offset {
            self.ack_offset = ack;
            self.trim_segments();
            self.rto = self.limits.rto_initial;
            self.rto_anchor = now;
            self.refresh_half_close_progress(now);
        }
        if let Some(fin_offset) = self.server_fin_offset
            && self.server_fin_sent_at.is_some()
            && ack >= fin_offset
        {
            self.server_fin_acked = true;
        }
        true
    }

    #[allow(clippy::while_let_loop)]
    fn trim_segments(&mut self) {
        loop {
            let Some(front) = self.segments.front() else {
                break;
            };
            let front_offset = front.offset;
            let front_len = front.data.len();
            let end = front_offset + front_len as u64;
            if end <= self.ack_offset {
                let Some(seg) = self.segments.pop_front() else {
                    break;
                };
                self.retrans_bytes = self.retrans_bytes.saturating_sub(seg.data.len());
                if let Some(lane_id) = seg.lane
                    && let Some(lane) = self.lanes.get_mut(&lane_id)
                {
                    lane.in_flight = lane.in_flight.saturating_sub(seg.data.len());
                }
            } else if front_offset < self.ack_offset {
                let trim = (self.ack_offset - front_offset) as usize;
                let trim = trim.min(front_len);
                let lane_id = front.lane;
                let Some(front) = self.segments.front_mut() else {
                    break;
                };
                front.data = front.data.slice(trim..);
                front.offset = self.ack_offset;
                self.retrans_bytes = self.retrans_bytes.saturating_sub(trim);
                if let Some(lane_id) = lane_id
                    && let Some(lane) = self.lanes.get_mut(&lane_id)
                {
                    lane.in_flight = lane.in_flight.saturating_sub(trim);
                }
                break;
            } else {
                break;
            }
        }
    }

    async fn on_target_data(&mut self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        let len = data.len();
        if let Some(bucket) = self.bucket.as_ref() {
            bucket.acquire(len).await;
        }
        self.storage.down.fetch_add(len as u64, Ordering::Relaxed);
        self.total_down += len as u64;
        self.segments.push_back(OutSegment {
            offset: self.send_next,
            data: Bytes::copy_from_slice(data),
            lane: None,
            sent_at: None,
        });
        self.retrans_bytes += len;
        self.send_next += len as u64;
        // Fresh target data turns `stalled()` true. An idle session does not
        // run the stall clock, so `last_progress` may be older than
        // `progress_timeout`; count this local progress now or the next timer
        // check would reclaim the session with RST(3) before the DATA is sent.
        // Mirrors the client's `AppEvent::Data` handling; taken after the rate
        // bucket await so a throttled write does not stamp a stale instant.
        self.last_progress = Instant::now();
    }

    /// Target TCP reached EOF. The resulting server FIN makes `stalled()`
    /// true, so refresh the progress clock first; mirrors the client's
    /// `AppEvent::Eof` handling and prevents an idle session from being reset
    /// before its FIN is delivered.
    fn on_target_eof(&mut self, now: Instant) {
        self.target_eof = true;
        self.last_progress = now;
        self.mark_half_closed(now);
    }

    fn on_target_written(&mut self, mut n: usize) {
        let written = n;
        if n == 0 {
            return;
        }
        while n > 0 {
            let Some(front_len) = self.to_target.front().map(Bytes::len) else {
                break;
            };
            if front_len <= n {
                n -= front_len;
                self.to_target.pop_front();
            } else {
                let Some(front) = self.to_target.pop_front() else {
                    break;
                };
                self.to_target.push_front(front.slice(n..));
                n = 0;
            }
        }
        self.to_target_bytes = self.to_target_bytes.saturating_sub(written);
        self.need_ack = true;
    }

    fn finish(mut self) {
        if let Some(code) = self.close_reason.and_then(CloseReason::rst_code) {
            let frame = encode_rst(code);
            for lane in self.lanes.values() {
                let _ = lane.tx.try_send(frame.clone());
            }
        }
        let remaining_lanes = self.lanes.len() as u64;
        let lanes = std::mem::take(&mut self.lanes);
        for (_, lane) in lanes {
            lane.kill.cancel();
        }
        self.segments.clear();
        self.recv_segments.clear();
        self.to_target.clear();
        self.manager.remove_session(&self.conn_id, &self.self_tx);
        let stats = &self.manager.stats;
        stats.sessions_active.fetch_sub(1, Ordering::Relaxed);
        stats.sessions_closed.fetch_add(1, Ordering::Relaxed);
        if remaining_lanes > 0 {
            stats
                .lanes_active
                .fetch_sub(remaining_lanes, Ordering::Relaxed);
            stats
                .lanes_closed
                .fetch_add(remaining_lanes, Ordering::Relaxed);
        }
        let reason = self.close_reason.unwrap_or(CloseReason::Clean);
        info!(
            conn_id = %conn_prefix(&self.conn_id),
            user = self.uid,
            reason = reason.label(),
            up_bytes = self.total_up,
            down_bytes = self.total_down,
            "multipath session closed"
        );
    }
}

async fn run_session(actor: SessionActor, mut rx: mpsc::Receiver<SessionMsg>, target: TcpStream) {
    let (mut target_reader, mut target_writer) = target.into_split();
    let mut actor = actor;
    let mut read_buf = [0u8; READ_CHUNK];
    loop {
        if actor.session_complete() {
            actor.close_reason = Some(CloseReason::Clean);
            break;
        }
        let now = Instant::now();
        if actor.check_timers(now) {
            break;
        }
        actor.flush_outbound(now);

        let deadline = actor.next_deadline(Instant::now());
        let read_max = actor.max_read_len();
        let front = actor.to_target.front().cloned();
        let do_shutdown =
            actor.client_fin_reached && actor.to_target.is_empty() && !actor.target_wr_shutdown;
        let target_op_enabled = do_shutdown || front.is_some();
        let cancel = actor.cancel.clone();
        let target_op = async {
            if do_shutdown {
                target_writer.shutdown().await.map(|()| (true, 0usize))
            } else {
                match &front {
                    Some(bytes) => target_writer.write(bytes).await.map(|n| (false, n)),
                    None => Ok((false, 0usize)),
                }
            }
        };
        tokio::select! {
            msg = rx.recv() => match msg {
                Some(msg) => {
                    if !actor.handle_msg(msg, Instant::now()).await {
                        break;
                    }
                }
                None => break,
            },
            res = target_reader.read(&mut read_buf[..read_max]), if read_max > 0 => match res {
                Ok(0) => actor.on_target_eof(Instant::now()),
                Ok(n) => actor.on_target_data(&read_buf[..n]).await,
                Err(_) => {
                    actor.close_reason = Some(CloseReason::InternalError);
                    break;
                }
            },
            res = target_op, if target_op_enabled => match res {
                Ok((true, _)) => {
                    actor.target_wr_shutdown = true;
                    actor.need_ack = true;
                    actor.mark_half_closed(Instant::now());
                }
                Ok((false, n)) => actor.on_target_written(n),
                Err(_) => {
                    actor.close_reason = Some(CloseReason::InternalError);
                    break;
                }
            },
            () = sleep_until(tokio::time::Instant::from_std(deadline)) => {}
            () = cancel.cancelled() => {
                actor.close_reason = Some(CloseReason::Cancelled);
                break;
            }
        }
    }
    actor.finish();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_hash_matches_contract_vectors() {
        let ipv4 = TargetAddress::Ip("1.2.3.4".parse().unwrap());
        assert_eq!(hex::encode(target_hash(&ipv4, 443)), "8340d682ed6601d1");
        let domain = TargetAddress::Domain("example.com".to_owned());
        assert_eq!(hex::encode(target_hash(&domain, 443)), "2a59b420cc925645");
        let ipv6 = TargetAddress::Ip("2001:db8::1".parse().unwrap());
        assert_eq!(hex::encode(target_hash(&ipv6, 443)), "d5579778af6d5329");
    }

    #[test]
    fn frame_decode_handles_partial_and_large_frames() {
        let mut buf = BytesMut::new();
        let frame = encode_data(7, 0, 0, b"abc");
        buf.extend_from_slice(&frame[..10]);
        assert!(decode_frame(&mut buf).unwrap().is_none());
        buf.extend_from_slice(&frame[10..]);
        let decoded = decode_frame(&mut buf).unwrap().unwrap();
        assert_eq!(decoded.kind, FT_DATA);
        assert_eq!(decoded.offset, 7);
        assert_eq!(&decoded.payload[..], b"abc");
        let mut bad = BytesMut::new();
        bad.put_u8(FT_DATA);
        bad.put_u8(0);
        bad.put_u8(MP_VERSION);
        bad.put_u8(0);
        bad.put_u32(MAX_MP_PAYLOAD as u32 + 1);
        bad.put_u64(0);
        bad.put_u32(0);
        assert_eq!(decode_frame(&mut bad), Err(FrameError::PayloadTooLarge));
    }
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod integration_tests {
    use super::*;
    use crate::config::RuntimeConfig;
    use crate::panel::NodeInfo;
    use crate::state::{NodeState, UserEntry};
    use crate::vless::{DnsCache, serve};
    use std::net::{IpAddr, Ipv4Addr};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// Start an echo-like target that reads all bytes until EOF and replies.
    async fn start_target(
        behavior: impl FnOnce(
            TcpStream,
        )
            -> std::pin::Pin<Box<dyn std::future::Future<Output = Vec<u8>> + Send>>
        + Send
        + 'static,
    ) -> (u16, tokio::task::JoinHandle<Vec<u8>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            behavior(stream).await
        });
        (port, task)
    }

    async fn new_context(uuid: Uuid) -> Arc<VlessContext> {
        context_with_limits(uuid, MultipathLimits::default())
    }

    fn context_with_limits(uuid: Uuid, limits: MultipathLimits) -> Arc<VlessContext> {
        let state = NodeState::new();
        state.users.apply(vec![(
            uuid,
            UserEntry {
                uid: 7,
                speed_limit: 0,
                device_limit: 0,
            },
        )]);
        let state = Arc::new(NodeState {
            users: Arc::clone(&state.users),
            counters: Arc::clone(&state.counters),
            limiter: Arc::clone(&state.limiter),
            links: Arc::clone(&state.links),
            multipath: Arc::new(MultipathManager::with_limits(limits)),
        });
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

    fn vless_request(uuid: Uuid, port: u16, target: Ipv4Addr) -> Vec<u8> {
        let mut data = vec![0u8];
        data.extend_from_slice(uuid.as_bytes());
        data.push(0);
        data.push(VLESS_CMD_MULTIPATH);
        data.extend_from_slice(&port.to_be_bytes());
        data.push(1);
        data.extend_from_slice(&target.octets());
        data
    }

    fn hello_payload(
        conn_id: &[u8; 16],
        target: &TargetAddress,
        port: u16,
        max_payload: u32,
    ) -> Bytes {
        let mut payload = BytesMut::new();
        payload.put_slice(conn_id);
        payload.put_u8(1);
        payload.put_u8(1);
        payload.put_u16(0);
        payload.put_u32(MAX_RECV_WINDOW);
        payload.put_u32(max_payload);
        payload.put_slice(&target_hash(target, port));
        payload.freeze()
    }

    fn join_payload(conn_id: &[u8; 16], lane_id: u32) -> Bytes {
        let mut payload = BytesMut::new();
        payload.put_slice(conn_id);
        payload.put_u32(lane_id);
        payload.put_u16(0);
        payload.put_u32(MAX_RECV_WINDOW);
        payload.freeze()
    }

    async fn open_lane(
        context: &Arc<VlessContext>,
        uuid: Uuid,
        port: u16,
    ) -> (
        tokio::io::DuplexStream,
        tokio::task::JoinHandle<anyhow::Result<()>>,
    ) {
        let (client, server) = tokio::io::duplex(1 << 20);
        let ctx = context.clone();
        let task =
            tokio::spawn(
                async move { serve(server, None, IpAddr::V4(Ipv4Addr::LOCALHOST), ctx).await },
            );
        let req = vless_request(uuid, port, Ipv4Addr::LOCALHOST);
        let mut client = client;
        // request header + first frame written separately by caller? Write header now.
        client.write_all(&req).await.unwrap();
        (client, task)
    }

    async fn read_frame(stream: &mut tokio::io::DuplexStream, buf: &mut BytesMut) -> Frame {
        loop {
            if let Ok(Some(frame)) = decode_frame(buf) {
                return frame;
            }
            let n = stream.read_buf(buf).await.unwrap();
            assert!(n > 0, "lane closed while awaiting frame");
        }
    }

    async fn read_accept(stream: &mut tokio::io::DuplexStream, buf: &mut BytesMut) -> (u32, u8) {
        let mut head = [0u8; 2];
        stream.read_exact(&mut head).await.unwrap();
        assert_eq!(head, [0, 0]);
        let frame = read_frame(stream, buf).await;
        assert_eq!(frame.kind, FT_ACCEPT);
        let lane_id = be_u32(&frame.payload[16..20]).unwrap();
        let ver = frame.payload[20];
        (lane_id, ver)
    }

    #[tokio::test]
    async fn hello_and_join_and_bidirectional_data() {
        let uuid = Uuid::new_v4();
        let (port, target_task) = start_target(|mut stream| {
            Box::pin(async move {
                let mut data = Vec::new();
                stream.read_to_end(&mut data).await.unwrap();
                stream.write_all(&data).await.unwrap();
                stream.shutdown().await.unwrap();
                data
            })
        })
        .await;
        let context = new_context(uuid).await;
        let conn_id = [9u8; 16];
        let target = TargetAddress::Ip(IpAddr::V4(Ipv4Addr::LOCALHOST));

        let (mut lane0, _task0) = open_lane(&context, uuid, port).await;
        let mut buf0 = BytesMut::new();
        lane0
            .write_all(&encode_frame(
                FT_HELLO,
                0,
                0,
                0,
                &hello_payload(&conn_id, &target, port, 16384),
            ))
            .await
            .unwrap();
        let (lane_id, ver) = read_accept(&mut lane0, &mut buf0).await;
        assert_eq!((lane_id, ver), (0, 1));

        let (mut lane1, _task1) = open_lane(&context, uuid, port).await;
        let mut buf1 = BytesMut::new();
        lane1
            .write_all(&encode_frame(FT_JOIN, 0, 0, 0, &join_payload(&conn_id, 1)))
            .await
            .unwrap();
        let (lane_id, ver) = read_accept(&mut lane1, &mut buf1).await;
        assert_eq!((lane_id, ver), (1, 1));

        let payload: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        for (i, chunk) in payload.chunks(16384).enumerate() {
            let frame = encode_data((i * 16384) as u64, 0, 0, chunk);
            if i % 2 == 0 {
                lane0.write_all(&frame).await.unwrap();
            } else {
                lane1.write_all(&frame).await.unwrap();
            }
        }
        let fin_offset = payload.len() as u64;
        lane0
            .write_all(&encode_data(fin_offset, DATA_FLAG_FIN, 0, &[]))
            .await
            .unwrap();
        lane1.flush().await.unwrap();

        // Collect download data across both lanes and ack. Frames can arrive
        // out of order across lanes, so keep an offset map like a client would.
        let mut received: BTreeMap<u64, Vec<u8>> = BTreeMap::new();
        let mut acked: u64 = 0;
        let mut buf0 = BytesMut::new();
        let mut buf1 = BytesMut::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let mut drained = true;
            while drained {
                drained = false;
                for idx in 0..2 {
                    let cur = if idx == 0 { &mut buf0 } else { &mut buf1 };
                    while let Ok(Some(frame)) = decode_frame(cur) {
                        match frame.kind {
                            FT_DATA => {
                                received.insert(frame.offset, frame.payload.to_vec());
                                while let Some(next) = received.get(&acked).cloned() {
                                    acked += next.len() as u64;
                                    received.remove(&(acked - next.len() as u64));
                                }
                                let ack = encode_ack(acked, MAX_RECV_WINDOW);
                                let stream = if idx == 0 { &mut lane0 } else { &mut lane1 };
                                let _ = stream.write_all(&ack).await;
                            }
                            FT_ACK | FT_PONG => {}
                            other => panic!("unexpected frame {other:02x}"),
                        }
                        drained = true;
                    }
                }
            }
            if acked >= payload.len() as u64 {
                break;
            }
            let read0 = tokio::time::timeout_at(deadline, lane0.read_buf(&mut buf0));
            let read1 = tokio::time::timeout_at(deadline, lane1.read_buf(&mut buf1));
            tokio::pin!(read0);
            tokio::pin!(read1);
            tokio::select! {
                res = &mut read0 => {
                    let n = res.unwrap().unwrap();
                    assert!(n > 0, "lane0 closed early");
                }
                res = &mut read1 => {
                    let n = res.unwrap().unwrap();
                    assert!(n > 0, "lane1 closed early");
                }
            }
        }
        assert_eq!(acked, payload.len() as u64);
        assert!(received.is_empty());
        // Send FIN back to the client is implicit from target EOF; verify target got data.
        drop(lane0);
        drop(lane1);
        let _ = tokio::time::timeout(Duration::from_secs(5), target_task)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn join_reject_codes_and_version() {
        let uuid = Uuid::new_v4();
        let (port, _target_task) = start_target(|mut stream| {
            Box::pin(async move {
                let mut data = Vec::new();
                let _ = stream.read_to_end(&mut data).await;
                data
            })
        })
        .await;
        let context = new_context(uuid).await;
        let target = TargetAddress::Ip(IpAddr::V4(Ipv4Addr::LOCALHOST));

        // Unknown session -> REJECT code 4
        let (mut lane, _task) = open_lane(&context, uuid, port).await;
        let mut buf = BytesMut::new();
        lane.write_all(&encode_frame(
            FT_JOIN,
            0,
            0,
            0,
            &join_payload(&[1u8; 16], 1),
        ))
        .await
        .unwrap();
        let mut head = [0u8; 2];
        lane.read_exact(&mut head).await.unwrap();
        let frame = read_frame(&mut lane, &mut buf).await;
        assert_eq!(frame.kind, FT_REJECT);
        assert_eq!(
            be_u16(&frame.payload[16..18]).unwrap(),
            REJECT_UNKNOWN_SESSION
        );

        // Version range disjoint -> REJECT code 1
        let (mut lane, _task) = open_lane(&context, uuid, port).await;
        let mut buf = BytesMut::new();
        let mut payload = hello_payload(&[2u8; 16], &target, port, 16384).to_vec();
        payload[16] = 2;
        payload[17] = 3;
        lane.write_all(&encode_frame(FT_HELLO, 0, 0, 0, &payload))
            .await
            .unwrap();
        let mut head = [0u8; 2];
        lane.read_exact(&mut head).await.unwrap();
        let frame = read_frame(&mut lane, &mut buf).await;
        assert_eq!(
            be_u16(&frame.payload[16..18]).unwrap(),
            REJECT_UNSUPPORTED_VERSION
        );

        // Target hash mismatch -> REJECT code 3
        let (mut lane, _task) = open_lane(&context, uuid, port).await;
        lane.write_all(&encode_frame(
            FT_HELLO,
            0,
            0,
            0,
            &hello_payload(&[3u8; 16], &target, port + 1, 16384),
        ))
        .await
        .unwrap();
        let mut buf = BytesMut::new();
        let mut head = [0u8; 2];
        lane.read_exact(&mut head).await.unwrap();
        let frame = read_frame(&mut lane, &mut buf).await;
        assert_eq!(
            be_u16(&frame.payload[16..18]).unwrap(),
            REJECT_TARGET_MISMATCH
        );

        // max_payload = 0 -> REJECT code 1
        let (mut lane, _task) = open_lane(&context, uuid, port).await;
        lane.write_all(&encode_frame(
            FT_HELLO,
            0,
            0,
            0,
            &hello_payload(&[4u8; 16], &target, port, 0),
        ))
        .await
        .unwrap();
        let mut buf = BytesMut::new();
        let mut head = [0u8; 2];
        lane.read_exact(&mut head).await.unwrap();
        let frame = read_frame(&mut lane, &mut buf).await;
        assert_eq!(
            be_u16(&frame.payload[16..18]).unwrap(),
            REJECT_UNSUPPORTED_VERSION
        );

        let _ = context;
    }

    #[tokio::test]
    async fn hello_creates_session_and_duplicate_conn_id_rejected() {
        let uuid = Uuid::new_v4();
        let (port, _target_task) = start_target(|mut stream| {
            Box::pin(async move {
                let mut data = Vec::new();
                let _ = stream.read_to_end(&mut data).await;
                data
            })
        })
        .await;
        let context = new_context(uuid).await;
        let target = TargetAddress::Ip(IpAddr::V4(Ipv4Addr::LOCALHOST));
        let conn_id = [5u8; 16];
        let (mut lane0, _t0) = open_lane(&context, uuid, port).await;
        lane0
            .write_all(&encode_frame(
                FT_HELLO,
                0,
                0,
                0,
                &hello_payload(&conn_id, &target, port, 16384),
            ))
            .await
            .unwrap();
        let mut buf = BytesMut::new();
        let _ = read_accept(&mut lane0, &mut buf).await;
        assert_eq!(context.state.multipath.session_count(), 1);

        // Same conn_id again -> REJECT code 6
        let (mut lane1, _t1) = open_lane(&context, uuid, port).await;
        lane1
            .write_all(&encode_frame(
                FT_HELLO,
                0,
                0,
                0,
                &hello_payload(&conn_id, &target, port, 16384),
            ))
            .await
            .unwrap();
        let mut head = [0u8; 2];
        lane1.read_exact(&mut head).await.unwrap();
        let frame = read_frame(&mut lane1, &mut buf).await;
        assert_eq!(
            be_u16(&frame.payload[16..18]).unwrap(),
            REJECT_OWNER_MISMATCH
        );

        // Invalid lane id 0 -> RST code 1 (does not disturb the existing session)
        let (mut lane3, _t3) = open_lane(&context, uuid, port).await;
        lane3
            .write_all(&encode_frame(FT_JOIN, 0, 0, 0, &join_payload(&conn_id, 0)))
            .await
            .unwrap();
        lane3.read_exact(&mut head).await.unwrap();
        let frame = read_frame(&mut lane3, &mut buf).await;
        assert_eq!(frame.kind, FT_RST);
        assert_eq!(be_u16(&frame.payload[0..2]).unwrap(), RST_PROTOCOL_ERROR);
        assert_eq!(context.state.multipath.session_count(), 1);

        // Join from another valid user -> REJECT code 6 (same session stays)
        let other = Uuid::new_v4();
        context.state.users.apply(vec![(
            other,
            UserEntry {
                uid: 8,
                speed_limit: 0,
                device_limit: 0,
            },
        )]);
        let (mut lane2, _t2) = open_lane(&context, other, port).await;
        lane2
            .write_all(&encode_frame(FT_JOIN, 0, 0, 0, &join_payload(&conn_id, 1)))
            .await
            .unwrap();
        lane2.read_exact(&mut head).await.unwrap();
        let frame = read_frame(&mut lane2, &mut buf).await;
        assert_eq!(
            be_u16(&frame.payload[16..18]).unwrap(),
            REJECT_OWNER_MISMATCH
        );
    }

    #[tokio::test]
    async fn quota_rejects_extra_sessions() {
        let uuid = Uuid::new_v4();
        let (port, _target_task) = start_target(|mut stream| {
            Box::pin(async move {
                let mut data = Vec::new();
                let _ = stream.read_to_end(&mut data).await;
                data
            })
        })
        .await;
        let mut limits = MultipathLimits::default();
        limits.max_sessions = 1;
        let state = NodeState::new();
        state.users.apply(vec![(
            uuid,
            UserEntry {
                uid: 7,
                speed_limit: 0,
                device_limit: 0,
            },
        )]);
        let state = Arc::new(NodeState {
            users: state.users.clone(),
            counters: Arc::clone(&state.counters),
            limiter: Arc::clone(&state.limiter),
            links: Arc::clone(&state.links),
            multipath: Arc::new(MultipathManager::with_limits(limits)),
        });
        let mut runtime = RuntimeConfig::default();
        runtime.allow_private_targets = true;
        let limited_context = Arc::new(VlessContext {
            state,
            runtime: Arc::new(runtime),
            node: Arc::new(NodeInfo::default()),
            encryption: None,
            cancel: CancellationToken::new(),
            dns: DnsCache::default(),
        });
        let target = TargetAddress::Ip(IpAddr::V4(Ipv4Addr::LOCALHOST));
        let (mut lane0, _t0) = open_lane(&limited_context, uuid, port).await;
        lane0
            .write_all(&encode_frame(
                FT_HELLO,
                0,
                0,
                0,
                &hello_payload(&[7u8; 16], &target, port, 16384),
            ))
            .await
            .unwrap();
        let mut buf = BytesMut::new();
        let _ = read_accept(&mut lane0, &mut buf).await;
        let (mut lane1, _t1) = open_lane(&limited_context, uuid, port).await;
        lane1
            .write_all(&encode_frame(
                FT_HELLO,
                0,
                0,
                0,
                &hello_payload(&[8u8; 16], &target, port, 16384),
            ))
            .await
            .unwrap();
        let mut head = [0u8; 2];
        lane1.read_exact(&mut head).await.unwrap();
        let frame = read_frame(&mut lane1, &mut buf).await;
        assert_eq!(be_u16(&frame.payload[16..18]).unwrap(), REJECT_QUOTA);
    }

    async fn open_session(
        context: &Arc<VlessContext>,
        uuid: Uuid,
        port: u16,
        conn_id: [u8; 16],
    ) -> (
        tokio::io::DuplexStream,
        BytesMut,
        tokio::task::JoinHandle<anyhow::Result<()>>,
    ) {
        let (mut lane, task) = open_lane(context, uuid, port).await;
        let target = TargetAddress::Ip(IpAddr::V4(Ipv4Addr::LOCALHOST));
        lane.write_all(&encode_frame(
            FT_HELLO,
            0,
            0,
            0,
            &hello_payload(&conn_id, &target, port, 16384),
        ))
        .await
        .unwrap();
        let mut buf = BytesMut::new();
        let (lane_id, ver) = read_accept(&mut lane, &mut buf).await;
        assert_eq!((lane_id, ver), (0, 1));
        (lane, buf, task)
    }

    async fn join_lane(
        context: &Arc<VlessContext>,
        uuid: Uuid,
        port: u16,
        conn_id: [u8; 16],
        lane_id: u32,
    ) -> (
        tokio::io::DuplexStream,
        BytesMut,
        tokio::task::JoinHandle<anyhow::Result<()>>,
    ) {
        let (mut lane, task) = open_lane(context, uuid, port).await;
        lane.write_all(&encode_frame(
            FT_JOIN,
            0,
            0,
            0,
            &join_payload(&conn_id, lane_id),
        ))
        .await
        .unwrap();
        let mut buf = BytesMut::new();
        let (id, ver) = read_accept(&mut lane, &mut buf).await;
        assert_eq!((id, ver), (lane_id, 1));
        (lane, buf, task)
    }

    #[test]
    fn resource_limits_match_contract_revision() {
        assert_eq!(MAX_LANES, 8);
        assert_eq!(PER_LANE_RESERVE, 256 * 1024);
        assert_eq!(MAX_SESSIONS, 32);
        // 4 MiB recv_window + 4 MiB retransmit cache + 8 * 256 KiB lane reserve.
        assert_eq!(SESSION_RESERVATION, 10_485_760);
        assert_eq!(SESSION_MEMORY_BUDGET, 335_544_320);
        let limits = MultipathLimits::default();
        assert_eq!(limits.max_lanes, 8);
        assert_eq!(limits.session_reservation, 10_485_760);
        assert_eq!(limits.memory_budget, 335_544_320);
        assert_eq!(limits.last_lane_ttl, Duration::from_secs(45));
        assert_eq!(limits.last_lane_idle_ttl, Duration::from_secs(5));
    }

    #[tokio::test]
    async fn eight_lanes_join_and_ninth_join_rejected_with_quota() {
        let uuid = Uuid::new_v4();
        let (port, _target_task) = start_target(|mut stream| {
            Box::pin(async move {
                let mut data = Vec::new();
                let _ = stream.read_to_end(&mut data).await;
                data
            })
        })
        .await;
        let context = new_context(uuid).await;
        let conn_id = [41u8; 16];
        let (lane0, buf0, t0) = open_session(&context, uuid, port, conn_id).await;
        let mut lanes = vec![(lane0, buf0)];
        let mut tasks = vec![t0];
        // Primary lane 0 plus JOIN lanes 1..=7 -> 8 lanes total.
        for lane_id in 1..=7u32 {
            let (lane, buf, task) = join_lane(&context, uuid, port, conn_id, lane_id).await;
            lanes.push((lane, buf));
            tasks.push(task);
        }
        assert_eq!(context.state.multipath.session_count(), 1);
        assert_eq!(
            context
                .state
                .multipath
                .stats
                .join_ok
                .load(Ordering::Relaxed),
            7
        );
        assert_eq!(
            context
                .state
                .multipath
                .stats
                .lanes_active
                .load(Ordering::Relaxed),
            8
        );

        // 9th lane (lane_id 8) must be rejected with REJECT code=5.
        let (mut extra, _t_extra) = open_lane(&context, uuid, port).await;
        extra
            .write_all(&encode_frame(FT_JOIN, 0, 0, 0, &join_payload(&conn_id, 8)))
            .await
            .unwrap();
        let mut head = [0u8; 2];
        extra.read_exact(&mut head).await.unwrap();
        assert_eq!(head, [0, 0]);
        let mut extra_buf = BytesMut::new();
        let frame = read_frame(&mut extra, &mut extra_buf).await;
        assert_eq!(frame.kind, FT_REJECT);
        assert_eq!(be_u16(&frame.payload[16..18]).unwrap(), REJECT_QUOTA);
        assert_eq!(
            context
                .state
                .multipath
                .stats
                .quota_rejects
                .load(Ordering::Relaxed),
            1
        );

        // The rejected JOIN must not disturb the existing 8-lane session.
        assert_eq!(context.state.multipath.session_count(), 1);
        assert_eq!(
            context
                .state
                .multipath
                .stats
                .lanes_active
                .load(Ordering::Relaxed),
            8
        );
        // Existing lanes are still usable: a PING on lane 0 and lane 7 still
        // gets a PONG back, proving the actor and both lanes are alive.
        for idx in [0usize, lanes.len() - 1] {
            let nonce = 0x0102_0304_0506_0708u64 ^ idx as u64;
            let (lane, buf) = &mut lanes[idx];
            lane.write_all(&encode_frame(FT_PING, 0, 0, 0, &nonce.to_be_bytes()))
                .await
                .unwrap();
            let mut pong = None;
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            while pong.is_none() {
                let frame = tokio::time::timeout_at(deadline, read_frame(lane, buf))
                    .await
                    .unwrap();
                if frame.kind == FT_PONG {
                    pong = Some(frame);
                }
            }
            assert_eq!(be_u64(&pong.unwrap().payload).unwrap(), nonce);
        }
        drop(lanes);
        drop(tasks);
    }

    #[tokio::test]
    async fn out_of_order_duplicate_and_clipped_data_reassembles() {
        let uuid = Uuid::new_v4();
        let (port, target_task) = start_target(|mut stream| {
            Box::pin(async move {
                let mut data = Vec::new();
                stream.read_to_end(&mut data).await.unwrap();
                data
            })
        })
        .await;
        let context = new_context(uuid).await;
        let conn_id = [11u8; 16];
        let (mut lane0, mut buf0, _t0) = open_session(&context, uuid, port, conn_id).await;
        let _ = &mut buf0;
        let payload: Vec<u8> = (0..100_000u32).map(|i| (i * 7 % 251) as u8).collect();
        let frames: Vec<Vec<u8>> = payload.chunks(10000).map(|c| c.to_vec()).collect();
        // Send out of order: 5,3,1,0,4,2,9,7,6,8 with duplicates, then an
        // out-of-window offset.
        let order = [5usize, 3, 1, 0, 4, 2, 9, 7, 6, 8];
        for &idx in &order {
            let mut off = 0u64;
            for f in &frames[..idx] {
                off += f.len() as u64;
            }
            lane0
                .write_all(&encode_data(off, 0, 0, &frames[idx]))
                .await
                .unwrap();
        }
        // Duplicate of frame 2, and overlap (frame 2 repeated with offset inside window)
        lane0
            .write_all(&encode_data(20_000, 0, 0, &frames[2]))
            .await
            .unwrap();
        // Out-of-window far-future offset (must be clipped/dropped without corruption)
        lane0
            .write_all(&encode_data(1 << 40, 0, 0, b"future"))
            .await
            .unwrap();
        lane0
            .write_all(&encode_data(payload.len() as u64, DATA_FLAG_FIN, 0, &[]))
            .await
            .unwrap();
        // Wait for ACK covering everything.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let frame = tokio::time::timeout_at(deadline, read_frame(&mut lane0, &mut buf0))
                .await
                .unwrap();
            if frame.kind == FT_ACK && be_u64(&frame.payload[..8]).unwrap() == payload.len() as u64
            {
                break;
            }
        }
        let got = tokio::time::timeout(Duration::from_secs(5), target_task)
            .await
            .unwrap()
            .unwrap();
        use sha2::{Digest, Sha256};
        let mut h1 = Sha256::new();
        h1.update(&payload);
        let mut h2 = Sha256::new();
        h2.update(&got);
        assert_eq!(hex::encode(h1.finalize()), hex::encode(h2.finalize()));
        assert_eq!(got.len(), payload.len());
    }

    #[tokio::test]
    async fn out_of_order_data_beyond_shrunk_ack_window_still_accepted() {
        // Regression: out-of-order arrival shrinks the advertised ack_window();
        // frames already in flight to offsets inside [deliver_offset,
        // deliver_offset + recv_window) must still be accepted (contract §4.3),
        // otherwise each gap waits for a retransmit round-trip.
        let uuid = Uuid::new_v4();
        let (port, target_task) = start_target(|mut stream| {
            Box::pin(async move {
                let mut data = Vec::new();
                stream.read_to_end(&mut data).await.unwrap();
                data
            })
        })
        .await;
        let context = new_context(uuid).await;
        let conn_id = [21u8; 16];
        let (mut lane0, mut buf0, _t0) = open_session(&context, uuid, port, conn_id).await;

        let window = MAX_RECV_WINDOW as usize;
        let chunk = 16384usize;
        let head: Vec<u8> = (0..chunk as u32).map(|i| (i % 251) as u8).collect();
        // Fill nearly one window of out-of-order frames first: deliver_offset
        // stays 0, ack_window() shrinks toward zero. Then send the head frame
        // and one more 16 KiB frame that pushes past the gap.
        let mut tail: Vec<u8> = Vec::new();
        let mut off = chunk as u64;
        for n in 0..(window / chunk - 4) {
            let block: Vec<u8> = (0..chunk as u32)
                .map(|i| (n as u32 * 3 + i) % 251)
                .map(|v| v as u8)
                .collect();
            lane0
                .write_all(&encode_data(off, 0, 0, &block))
                .await
                .unwrap();
            tail.extend_from_slice(&block);
            off += chunk as u64;
        }
        // Head frame arrives last: reassembly should drain everything buffered
        // plus one following frame that sits at offsets >= deliver + ack_window
        // of the pre-head state.
        lane0.write_all(&encode_data(0, 0, 0, &head)).await.unwrap();
        let mut expected = head.clone();
        expected.extend_from_slice(&tail);
        let total = expected.len() as u64;
        lane0
            .write_all(&encode_data(total, DATA_FLAG_FIN, 0, &[]))
            .await
            .unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let frame = tokio::time::timeout_at(deadline, read_frame(&mut lane0, &mut buf0))
                .await
                .unwrap();
            if frame.kind == FT_ACK && be_u64(&frame.payload[..8]).unwrap() == total {
                break;
            }
        }
        let got = tokio::time::timeout(Duration::from_secs(5), target_task)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got.len(), expected.len());
        assert_eq!(got, expected);
    }

    #[tokio::test]
    async fn lane_disconnect_keeps_session_and_remaining_lane_finishes() {
        let uuid = Uuid::new_v4();
        let (port, target_task) = start_target(|mut stream| {
            Box::pin(async move {
                let mut data = Vec::new();
                stream.read_to_end(&mut data).await.unwrap();
                stream.write_all(&data).await.unwrap();
                stream.shutdown().await.unwrap();
                data
            })
        })
        .await;
        let context = new_context(uuid).await;
        let conn_id = [12u8; 16];
        let (mut lane0, buf0, _t0) = open_session(&context, uuid, port, conn_id).await;
        let (lane1, _buf1, _t1) = join_lane(&context, uuid, port, conn_id, 1).await;
        // Upload half, then drop lane1 without RST.
        let first: Vec<u8> = (0..30_000u32).map(|i| i as u8).collect();
        lane0
            .write_all(&encode_data(0, 0, 0, &first))
            .await
            .unwrap();
        drop(lane1);
        let second: Vec<u8> = (0..20_000u32).map(|i| (i * 3) as u8).collect();
        lane0
            .write_all(&encode_data(first.len() as u64, 0, 0, &second))
            .await
            .unwrap();
        let total = (first.len() + second.len()) as u64;
        lane0
            .write_all(&encode_data(total, DATA_FLAG_FIN, 0, &[]))
            .await
            .unwrap();
        // Receive download on lane0.
        let mut buf = buf0;
        let mut received = Vec::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let frame = tokio::time::timeout_at(deadline, read_frame(&mut lane0, &mut buf))
                .await
                .unwrap();
            if frame.kind == FT_DATA {
                if frame.flags & DATA_FLAG_FIN != 0 {
                    break;
                }
                if frame.offset as usize == received.len() {
                    received.extend_from_slice(&frame.payload);
                }
                let ack = encode_ack(received.len() as u64, MAX_RECV_WINDOW);
                lane0.write_all(&ack).await.unwrap();
            }
        }
        assert_eq!(received.len(), total as usize);
        assert_eq!(received[..first.len()], first[..]);
        assert_eq!(received[first.len()..], second[..]);
        let got = tokio::time::timeout(Duration::from_secs(5), target_task)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got.len(), total as usize);
    }

    #[tokio::test]
    async fn all_lanes_gone_reclaims_after_ttl() {
        let uuid = Uuid::new_v4();
        let (port, _target_task) = start_target(|mut stream| {
            Box::pin(async move {
                let mut data = Vec::new();
                let _ = stream.read_to_end(&mut data).await;
                data
            })
        })
        .await;
        let mut limits = MultipathLimits::default();
        limits.last_lane_ttl = Duration::from_millis(200);
        // The session is completely idle, so the shorter idle TTL applies.
        limits.last_lane_idle_ttl = Duration::from_millis(200);
        limits.rto_initial = Duration::from_millis(50);
        limits.rto_max = Duration::from_millis(200);
        let state = NodeState::new();
        state.users.apply(vec![(
            uuid,
            UserEntry {
                uid: 7,
                speed_limit: 0,
                device_limit: 0,
            },
        )]);
        let state = Arc::new(NodeState {
            users: Arc::clone(&state.users),
            counters: Arc::clone(&state.counters),
            limiter: Arc::clone(&state.limiter),
            links: Arc::clone(&state.links),
            multipath: Arc::new(MultipathManager::with_limits(limits)),
        });
        let mut runtime = RuntimeConfig::default();
        runtime.allow_private_targets = true;
        let context = Arc::new(VlessContext {
            state: state.clone(),
            runtime: Arc::new(runtime),
            node: Arc::new(NodeInfo::default()),
            encryption: None,
            cancel: CancellationToken::new(),
            dns: DnsCache::default(),
        });
        let (lane0, _buf0, _t0) = open_session(&context, uuid, port, [13u8; 16]).await;
        assert_eq!(state.multipath.session_count(), 1);
        drop(lane0);
        for _ in 0..100 {
            if state.multipath.session_count() == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(state.multipath.session_count(), 0);
        assert_eq!(state.multipath.reserved_bytes(), 0);
        assert_eq!(
            state
                .multipath
                .stats
                .sessions_active
                .load(Ordering::Relaxed),
            0
        );
        assert_eq!(
            state.multipath.stats.lanes_active.load(Ordering::Relaxed),
            0
        );
    }

    async fn wait_until(deadline: std::time::Duration, mut cond: impl FnMut() -> bool) -> bool {
        let started = std::time::Instant::now();
        while started.elapsed() < deadline {
            if cond() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        cond()
    }

    #[tokio::test]
    async fn idle_last_lane_frees_in_5s_while_busy_keeps_45s() {
        let uuid = Uuid::new_v4();
        // Multi-connection target that holds each connection open without
        // sending data, so every session stays idle until the test ends it.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let target_task = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut data = Vec::new();
                    let _ = stream.read_to_end(&mut data).await;
                });
            }
        });
        let mut limits = MultipathLimits::default();
        limits.last_lane_idle_ttl = Duration::from_millis(200);
        limits.last_lane_ttl = Duration::from_secs(2);
        limits.progress_timeout = Duration::from_secs(30);
        limits.half_close_ttl = Duration::from_secs(30);
        limits.rto_initial = Duration::from_secs(5);
        let context = context_with_limits(uuid, limits);

        // (1) Idle session: last lane closes -> reclaimed after the short
        // idle TTL (~200 ms), reservation released.
        let idle_conn = [51u8; 16];
        let (lane0, _buf0, _t0) = open_session(&context, uuid, port, idle_conn).await;
        let (lane1, _buf1, _t1) = join_lane(&context, uuid, port, idle_conn, 1).await;
        assert_eq!(context.state.multipath.session_count(), 1);
        assert_eq!(
            context.state.multipath.reserved_bytes(),
            SESSION_RESERVATION
        );
        // Dropping a non-last lane must not start any TTL.
        drop(lane1);
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(context.state.multipath.session_count(), 1);
        assert_eq!(
            context.state.multipath.reserved_bytes(),
            SESSION_RESERVATION
        );
        drop(lane0);
        assert!(
            wait_until(Duration::from_millis(900), || {
                context.state.multipath.session_count() == 0
            })
            .await,
            "idle session was not reclaimed by the short idle TTL"
        );
        assert_eq!(context.state.multipath.reserved_bytes(), 0);
        assert_eq!(
            context
                .state
                .multipath
                .stats
                .sessions_active
                .load(Ordering::Relaxed),
            0
        );

        // (2) In-flight unacknowledged data: when the last lane closes the
        // session is NOT reclaimed by the idle TTL; it is kept for the 45 s
        // (here 2 s) busy TTL and can be resumed by a JOIN before that.
        let busy_conn = [52u8; 16];
        let (mut busy_lane, mut busy_buf, _t_busy) =
            open_session(&context, uuid, port, busy_conn).await;
        // Unacked out-of-order DATA: creates a reassembly gap (stalled()).
        busy_lane
            .write_all(&encode_data(16384, 0, 0, b"gap"))
            .await
            .unwrap();
        // Drain the ACK the actor sends back, so the lane is known to have
        // processed the DATA before it is dropped.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let frame =
                tokio::time::timeout_at(deadline, read_frame(&mut busy_lane, &mut busy_buf))
                    .await
                    .unwrap();
            if frame.kind == FT_ACK {
                assert!(be_u64(&frame.payload[..8]).unwrap() <= 16384);
                break;
            }
        }
        drop(busy_lane);
        // Far beyond the 200 ms idle TTL, but still inside the busy TTL.
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert_eq!(
            context.state.multipath.session_count(),
            1,
            "busy session must not be reclaimed by the idle TTL"
        );
        // A JOIN before the busy TTL expires resumes the session.
        let (mut resumed, mut resumed_buf, _t_resumed) =
            join_lane(&context, uuid, port, busy_conn, 1).await;
        // Complete the stream: fill the gap and FIN; the target reads to EOF.
        resumed
            .write_all(&encode_data(0, 0, 0, &[0u8; 16384]))
            .await
            .unwrap();
        resumed
            .write_all(&encode_data(3 + 16384, DATA_FLAG_FIN, 0, &[]))
            .await
            .unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let frame =
                tokio::time::timeout_at(deadline, read_frame(&mut resumed, &mut resumed_buf))
                    .await
                    .unwrap();
            if frame.kind == FT_ACK {
                let acked = be_u64(&frame.payload[..8]).unwrap();
                if acked == 3 + 16384 {
                    break;
                }
            }
        }
        // Resume lane is readable after draining ACKs; drop it and let the
        // target observe the client FIN and close, so the session completes
        // or times out without leaking.
        drop(resumed);
        // (3) Half-closed session (client FIN seen) whose last lane closes is
        // also kept for the busy TTL, not the idle TTL.
        let half_conn = [53u8; 16];
        let (mut half_lane, _half_buf, _t_half) =
            open_session(&context, uuid, port, half_conn).await;
        half_lane
            .write_all(&encode_data(0, DATA_FLAG_FIN, 0, &[]))
            .await
            .unwrap();
        // Wait until the actor has seen the FIN (half-close state entered).
        tokio::time::sleep(Duration::from_millis(50)).await;
        drop(half_lane);
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert_eq!(
            context.state.multipath.session_count(),
            2,
            "half-closed session must not be reclaimed by the idle TTL"
        );
        // Wait out the busy TTL (2 s) -> both busy sessions are reclaimed.
        assert!(
            wait_until(Duration::from_secs(4), || {
                context.state.multipath.session_count() == 0
            })
            .await,
            "busy/half-closed sessions were not reclaimed after the busy TTL"
        );
        assert_eq!(context.state.multipath.reserved_bytes(), 0);
        target_task.abort();
    }

    #[tokio::test]
    async fn half_close_both_directions_and_rst() {
        let uuid = Uuid::new_v4();
        // Target reads until client EOF, then replies "bye" and closes.
        let (port, target_task) = start_target(|mut stream| {
            Box::pin(async move {
                let mut data = Vec::new();
                stream.read_to_end(&mut data).await.unwrap();
                stream.write_all(b"bye").await.unwrap();
                stream.shutdown().await.unwrap();
                data
            })
        })
        .await;
        let context = new_context(uuid).await;
        let conn_id = [14u8; 16];
        let (mut lane0, mut buf0, _t0) = open_session(&context, uuid, port, conn_id).await;
        lane0
            .write_all(&encode_data(0, 0, 0, b"hello"))
            .await
            .unwrap();
        lane0
            .write_all(&encode_data(5, DATA_FLAG_FIN, 0, &[]))
            .await
            .unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let mut reply = Vec::new();
        let mut fin_seen = false;
        while !fin_seen {
            let frame = tokio::time::timeout_at(deadline, read_frame(&mut lane0, &mut buf0))
                .await
                .unwrap();
            match frame.kind {
                FT_DATA if frame.flags & DATA_FLAG_FIN != 0 => {
                    fin_seen = true;
                    let ack = encode_ack(frame.offset, MAX_RECV_WINDOW);
                    lane0.write_all(&ack).await.unwrap();
                }
                FT_DATA => {
                    reply.extend_from_slice(&frame.payload);
                    let ack = encode_ack(reply.len() as u64, MAX_RECV_WINDOW);
                    lane0.write_all(&ack).await.unwrap();
                }
                FT_ACK => {}
                _ => {}
            }
        }
        assert_eq!(reply, b"bye");
        let got = tokio::time::timeout(Duration::from_secs(5), target_task)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got, b"hello");
        let _ = &mut buf0;

        // RST closes target TCP and reclaims session immediately.
        let (port2, target_task2) = start_target(|stream| {
            Box::pin(async move {
                let mut stream = stream;
                let mut buf = [0u8; 16];
                let _ = stream.read(&mut buf).await;
                // Keep the connection open until the peer closes.
                let n = stream.read(&mut buf).await.unwrap_or(0);
                vec![n as u8]
            })
        })
        .await;
        let conn2 = [15u8; 16];
        let (mut lane1, _b1, _t1) = open_session(&context, uuid, port2, conn2).await;
        lane1.write_all(&encode_data(0, 0, 0, b"x")).await.unwrap();
        lane1
            .write_all(&encode_frame(FT_RST, 0, 0, 0, &0u16.to_be_bytes()))
            .await
            .unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(5), target_task2).await;
        for _ in 0..50 {
            if context.state.multipath.session_count() == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(context.state.multipath.session_count(), 0);
    }

    #[tokio::test]
    async fn half_close_ttl_refreshes_while_peer_keeps_progressing() {
        // After the client's FIN the server must keep a long one-way download
        // alive while ACKs keep advancing; the 120 s half-close TTL is only a
        // no-progress fallback (contract §4.4).
        let uuid = Uuid::new_v4();
        let (port, target_task) = start_target(|mut stream| {
            Box::pin(async move {
                stream.read_to_end(&mut Vec::new()).await.unwrap();
                // Stream small chunks over a span longer than half_close_ttl
                // with ACKs flowing in between, then close.
                let mut sent = Vec::new();
                for i in 0..10u8 {
                    let chunk = [i; 8];
                    if stream.write_all(&chunk).await.is_err() {
                        break;
                    }
                    sent.extend_from_slice(&chunk);
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                let _ = stream.shutdown().await;
                sent
            })
        })
        .await;
        let mut limits = MultipathLimits::default();
        limits.half_close_ttl = Duration::from_millis(250);
        limits.progress_timeout = Duration::from_secs(5);
        limits.rto_initial = Duration::from_millis(50);
        limits.rto_max = Duration::from_millis(200);
        let state = NodeState::new();
        state.users.apply(vec![(
            uuid,
            UserEntry {
                uid: 7,
                speed_limit: 0,
                device_limit: 0,
            },
        )]);
        let state = Arc::new(NodeState {
            users: Arc::clone(&state.users),
            counters: Arc::clone(&state.counters),
            limiter: Arc::clone(&state.limiter),
            links: Arc::clone(&state.links),
            multipath: Arc::new(MultipathManager::with_limits(limits)),
        });
        let mut runtime = RuntimeConfig::default();
        runtime.allow_private_targets = true;
        let context = Arc::new(VlessContext {
            state: state.clone(),
            runtime: Arc::new(runtime),
            node: Arc::new(NodeInfo::default()),
            encryption: None,
            cancel: CancellationToken::new(),
            dns: DnsCache::default(),
        });
        let conn_id = [22u8; 16];
        let (mut lane0, mut buf0, _t0) = open_session(&context, uuid, port, conn_id).await;
        // Client half-closes first: FIN with no data, so the session enters
        // half-closed state immediately.
        lane0
            .write_all(&encode_data(0, DATA_FLAG_FIN, 0, &[]))
            .await
            .unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut reply = Vec::new();
        let fin_offset = loop {
            let frame = tokio::time::timeout_at(deadline, read_frame(&mut lane0, &mut buf0))
                .await
                .unwrap();
            match frame.kind {
                FT_DATA if frame.flags & DATA_FLAG_FIN != 0 => break frame.offset,
                FT_DATA => {
                    reply.extend_from_slice(&frame.payload);
                    let ack = encode_ack(reply.len() as u64, MAX_RECV_WINDOW);
                    lane0.write_all(&ack).await.unwrap();
                }
                FT_RST => panic!("session reset while half-closed progress was flowing"),
                _ => {}
            }
        };
        // Complete: confirm FIN and verify the full target payload arrived.
        lane0
            .write_all(&encode_ack(fin_offset, MAX_RECV_WINDOW))
            .await
            .unwrap();
        let got = tokio::time::timeout(Duration::from_secs(5), target_task)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reply, got);
        assert_eq!(reply.len(), 80);
    }

    /// Session actor with a single lane, for timer unit tests.
    fn actor_with_lane(
        limits: MultipathLimits,
    ) -> (
        SessionActor,
        mpsc::Receiver<SessionMsg>,
        mpsc::Receiver<Bytes>,
    ) {
        let manager = Arc::new(MultipathManager::with_limits(limits));
        let (self_tx, self_rx) = mpsc::channel(16);
        let (lane_tx, lane_rx) = mpsc::channel(16);
        let uuid = Uuid::new_v4();
        let storage = crate::state::TrafficCounters::new().storage(uuid);
        let init = SessionInit {
            conn_id: [1u8; 16],
            owner: uuid,
            uid: 7,
            target_key: Vec::new(),
            manager,
            self_tx,
            bucket: None,
            storage,
            cancel: CancellationToken::new(),
            client_window_cap: u64::from(MAX_RECV_WINDOW),
            server_send_payload: DEFAULT_DATA_PAYLOAD as usize,
            lane0_tx: lane_tx,
            lane0_kill: CancellationToken::new(),
        };
        (SessionActor::new(init), self_rx, lane_rx)
    }

    #[tokio::test]
    async fn target_data_after_long_idle_resets_stall_timer() {
        // An idle session has no in-flight work, so the stall clock does not
        // run and `last_progress` may be older than `progress_timeout`. Fresh
        // target data turns `stalled()` true; the session must not be
        // reclaimed with RST(3) before that data is sent (mirrors the client's
        // `AppEvent::Data` fix).
        let mut limits = MultipathLimits::default();
        limits.progress_timeout = Duration::from_secs(5);
        let (mut actor, _self_rx, _lane_rx) = actor_with_lane(limits);
        let now = Instant::now();
        actor.last_progress = now - Duration::from_secs(135);
        assert!(!actor.check_timers(now));
        actor.on_target_data(b"hello").await;
        assert!(actor.stalled());
        assert!(!actor.check_timers(Instant::now()));
        actor.flush_outbound(Instant::now());
        // Only genuinely stalled progress expires the session.
        assert!(actor.check_timers(Instant::now() + Duration::from_secs(6)));
        assert_eq!(actor.close_reason, Some(CloseReason::Timeout));
    }

    #[tokio::test]
    async fn target_eof_after_long_idle_resets_stall_timer() {
        // Target EOF makes the server emit a FIN, which turns `stalled()`
        // true; the stale idle timestamp must not RST(3) the session before
        // the FIN reaches the client.
        let mut limits = MultipathLimits::default();
        limits.progress_timeout = Duration::from_secs(5);
        let (mut actor, _self_rx, _lane_rx) = actor_with_lane(limits);
        let now = Instant::now();
        actor.last_progress = now - Duration::from_secs(135);
        actor.on_target_eof(now);
        assert!(!actor.check_timers(now));
        actor.flush_outbound(now);
        assert!(actor.server_fin_offset.is_some());
        assert!(!actor.check_timers(now + Duration::from_secs(1)));
        assert!(actor.check_timers(now + Duration::from_secs(6)));
        assert_eq!(actor.close_reason, Some(CloseReason::Timeout));
    }

    #[tokio::test]
    async fn idle_session_survives_target_data_and_eof_after_progress_timeout() {
        // End-to-end through `serve`/`run_session`: an idle multipath session
        // longer than `progress_timeout` must deliver target data and the
        // target FIN instead of being reclaimed with RST(3).
        let uuid = Uuid::new_v4();
        let (port_data, _target_data) = start_target(|mut stream| {
            Box::pin(async move {
                tokio::time::sleep(Duration::from_millis(1300)).await;
                let _ = stream.write_all(b"hi").await;
                let _ = stream.shutdown().await;
                Vec::new()
            })
        })
        .await;
        let (port_eof, _target_eof) = start_target(|mut stream| {
            Box::pin(async move {
                tokio::time::sleep(Duration::from_millis(1300)).await;
                let _ = stream.shutdown().await;
                Vec::new()
            })
        })
        .await;
        let mut limits = MultipathLimits::default();
        limits.progress_timeout = Duration::from_secs(1);
        let state = NodeState::new();
        state.users.apply(vec![(
            uuid,
            UserEntry {
                uid: 7,
                speed_limit: 0,
                device_limit: 0,
            },
        )]);
        let state = Arc::new(NodeState {
            users: Arc::clone(&state.users),
            counters: Arc::clone(&state.counters),
            limiter: Arc::clone(&state.limiter),
            links: Arc::clone(&state.links),
            multipath: Arc::new(MultipathManager::with_limits(limits)),
        });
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
        let (mut lane_data, mut buf_data, _t_data) =
            open_session(&context, uuid, port_data, [31u8; 16]).await;
        let (mut lane_eof, mut buf_eof, _t_eof) =
            open_session(&context, uuid, port_eof, [32u8; 16]).await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
        // Target pushes data then closes: expect DATA "hi" and FIN, never RST.
        let mut reply = Vec::new();
        let fin_offset = loop {
            let frame =
                tokio::time::timeout_at(deadline, read_frame(&mut lane_data, &mut buf_data))
                    .await
                    .unwrap();
            match frame.kind {
                FT_DATA if frame.flags & DATA_FLAG_FIN != 0 => break frame.offset,
                FT_DATA => reply.extend_from_slice(&frame.payload),
                FT_RST => panic!("idle session reset before target data was delivered"),
                _ => {}
            }
        };
        assert_eq!(reply, b"hi");
        assert_eq!(fin_offset, 2);
        lane_data
            .write_all(&encode_ack(fin_offset, MAX_RECV_WINDOW))
            .await
            .unwrap();
        // Target closes without data: expect FIN at offset 0, never RST.
        let eof_fin_offset = loop {
            let frame = tokio::time::timeout_at(deadline, read_frame(&mut lane_eof, &mut buf_eof))
                .await
                .unwrap();
            match frame.kind {
                FT_DATA if frame.flags & DATA_FLAG_FIN != 0 => break frame.offset,
                FT_DATA => panic!("unexpected data from EOF-only target"),
                FT_RST => panic!("idle session reset before target FIN was delivered"),
                _ => {}
            }
        };
        assert_eq!(eof_fin_offset, 0);
        lane_eof
            .write_all(&encode_ack(eof_fin_offset, MAX_RECV_WINDOW))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn data_after_fin_rejected_with_rst() {
        let uuid = Uuid::new_v4();
        let (port, _target_task) = start_target(|mut stream| {
            Box::pin(async move {
                let mut data = Vec::new();
                let _ = stream.read_to_end(&mut data).await;
                data
            })
        })
        .await;
        let context = new_context(uuid).await;
        let conn_id = [16u8; 16];
        let (mut lane0, mut buf0, _t0) = open_session(&context, uuid, port, conn_id).await;
        lane0
            .write_all(&encode_data(0, DATA_FLAG_FIN, 0, &[]))
            .await
            .unwrap();
        lane0
            .write_all(&encode_data(4, 0, 0, b"late"))
            .await
            .unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let frame = tokio::time::timeout_at(deadline, read_frame(&mut lane0, &mut buf0))
                .await
                .unwrap();
            if frame.kind == FT_RST {
                assert_eq!(be_u16(&frame.payload[0..2]).unwrap(), RST_PROTOCOL_ERROR);
                break;
            }
        }
        for _ in 0..50 {
            if context.state.multipath.session_count() == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(context.state.multipath.session_count(), 0);
    }

    #[tokio::test]
    async fn thirty_concurrent_sessions_within_quota_and_cleanup() {
        let uuid = Uuid::new_v4();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut data = Vec::new();
                    let _ = stream.read_to_end(&mut data).await;
                });
            }
        });
        let context = new_context(uuid).await;
        let mut lanes = Vec::new();
        let mut tasks = Vec::new();
        for i in 0..30u8 {
            let mut conn_id = [0u8; 16];
            conn_id[0] = i;
            let (lane, buf, task) = open_session(&context, uuid, port, conn_id).await;
            lanes.push((lane, buf));
            tasks.push(task);
        }
        assert_eq!(context.state.multipath.session_count(), 30);
        assert_eq!(
            context.state.multipath.reserved_bytes(),
            30 * SESSION_RESERVATION
        );
        // 30 concurrent sessions (300 MiB) must fit inside the default 320 MiB
        // process budget.
        const {
            assert!(30 * SESSION_RESERVATION <= SESSION_MEMORY_BUDGET);
        }
        // Close each session cleanly via RST (both directions) then drop lanes.
        for (lane, _buf) in &mut lanes {
            let rst = encode_frame(FT_RST, 0, 0, 0, &0u16.to_be_bytes());
            let _ = lane.write_all(&rst).await;
        }
        for (lane, _) in lanes {
            drop(lane);
        }
        drop(tasks);
        for _ in 0..100 {
            if context.state.multipath.session_count() == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(context.state.multipath.session_count(), 0);
        assert_eq!(context.state.multipath.reserved_bytes(), 0);
        assert_eq!(
            context
                .state
                .multipath
                .stats
                .sessions_active
                .load(Ordering::Relaxed),
            0
        );
        assert_eq!(
            context
                .state
                .multipath
                .stats
                .lanes_active
                .load(Ordering::Relaxed),
            0
        );
    }

    #[tokio::test]
    async fn unknown_command_closes_without_bytes_and_command1_unchanged() {
        let uuid = Uuid::new_v4();
        let context = new_context(uuid).await;
        let (mut client, server) = tokio::io::duplex(4096);
        let ctx = context.clone();
        let task =
            tokio::spawn(
                async move { serve(server, None, IpAddr::V4(Ipv4Addr::LOCALHOST), ctx).await },
            );
        let mut req = vless_request(uuid, 80, Ipv4Addr::LOCALHOST);
        req[18] = 4; // unknown command
        client.write_all(&req).await.unwrap();
        client.write_all(b"payload").await.unwrap();
        let mut out = Vec::new();
        let n = client.read_to_end(&mut out).await.unwrap();
        assert_eq!(n, 0, "unknown command must close without sending bytes");
        assert!(task.await.unwrap().is_err());

        // command 1 still relays (smoke)
        let echo = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = echo.local_addr().unwrap().port();
        let echo_task = tokio::spawn(async move {
            let (mut s, _) = echo.accept().await.unwrap();
            let mut b = [0u8; 32];
            let n = s.read(&mut b).await.unwrap();
            s.write_all(&b[..n]).await.unwrap();
            s.shutdown().await.unwrap();
        });
        let (mut client, server) = tokio::io::duplex(65536);
        let ctx = context.clone();
        let task =
            tokio::spawn(
                async move { serve(server, None, IpAddr::V4(Ipv4Addr::LOCALHOST), ctx).await },
            );
        let mut req = vless_request(uuid, port, Ipv4Addr::LOCALHOST);
        req[18] = 1;
        client.write_all(&req).await.unwrap();
        let mut head = [0u8; 2];
        client.read_exact(&mut head).await.unwrap();
        assert_eq!(head, [0, 0]);
        client.write_all(b"ping").await.unwrap();
        let mut resp = [0u8; 4];
        client.read_exact(&mut resp).await.unwrap();
        assert_eq!(&resp, b"ping");
        echo_task.await.unwrap();
        let _ = task.await;
    }
}
