#!/bin/bash
set -euo pipefail

DIR=/tmp/v2node-capability-e2e
SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
BIN=${BIN:-/opt/v2node-rust-target/debug}
NODE=$BIN/v2node-rust
PROBE=$BIN/vless_probe
GEN=$BIN/gen_x25519
MOCK=$SCRIPT_DIR/mock_panel.py
PORT=20010
PANEL=18090
HOST=hk2.example.com
UUID1=11111111-1111-1111-1111-111111111111

fail() {
  echo "CAPABILITY_E2E_FAIL: $*"
  echo "--- node.log ---"
  tail -n 120 "$DIR/node.log" 2>/dev/null || true
  echo "--- requests.log ---"
  cat "$DIR/requests.log" 2>/dev/null || true
  exit 1
}

rm -rf "$DIR"
mkdir -p "$DIR"

KEYS=$("$GEN")
PRIVATE=$(printf '%s\n' "$KEYS" | sed -n 's/^PRIVATE=//p')
PUBLIC=$(printf '%s\n' "$KEYS" | sed -n 's/^PUBLIC=//p')
[ -n "$PRIVATE" ] && [ -n "$PUBLIC" ] || fail "gen_x25519 failed"

cat > "$DIR/capability.json" <<EOF
{"node_id":10,"kid":"k2026-01","secret":"AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8","header":"X-Wxmuma-Capability"}
EOF

cat > "$DIR/config.json" <<EOF
{
  "Log": {"Level": "debug", "Output": "$DIR/node.log", "Access": "none", "Ansi": false},
  "Nodes": [
    {"ApiHost": "http://127.0.0.1:$PANEL", "NodeID": 10, "ApiKey": "test", "Timeout": 5, "RetryCount": 1}
  ],
  "PprofPort": 0,
  "Runtime": {
    "ConfigWatchIntervalSecs": 1,
    "PanelConnectTimeoutSecs": 3,
    "PanelRequestTimeoutSecs": 5,
    "PanelRetryBackoffMs": 100,
    "DefaultPullIntervalSecs": 60,
    "DefaultPushIntervalSecs": 60,
    "WsHandshakeTimeoutSecs": 4,
    "VlessHandshakeTimeoutSecs": 2,
    "WsMaxHeaderBytes": 8192,
    "WsMaxMessageBytes": 1048576,
    "WsEarlyDataMaxBytes": 2048,
    "ConnectionIdleTimeoutSecs": 120,
    "DrainTimeoutSecs": 2,
    "TcpConnectTimeoutSecs": 5,
    "UdpIdleTimeoutSecs": 5,
    "RelayBufferSize": 32768,
    "AllowPrivateTargets": true,
    "TlsHandshakeTimeoutSecs": 4,
    "TlsMinVersion": "1.2",
    "TlsMaxVersion": "1.3",
    "TlsAlpn": ["http/1.1"],
    "CertReloadIntervalSecs": 5
  },
  "Acme": {
    "DirectoryUrl": "https://acme-staging-v02.api.letsencrypt.org/directory",
    "Email": "",
    "AccountDir": "$DIR/acme",
    "Http01Bind": "127.0.0.1:8080",
    "RenewBeforeDays": 30,
    "RenewCheckIntervalSecs": 86400,
    "DnsProvider": "",
    "DnsEnv": {}
  }
}
EOF

cat > "$DIR/state.json" <<EOF
{
  "etag": "1",
  "node": {
    "listen_ip": "127.0.0.1",
    "server_port": $PORT,
    "network": "ws",
    "network_settings": {
      "path": "/cdn-api",
      "headers": {"Host": "$HOST"},
      "capability": {
        "mode": "required",
        "header": "X-Wxmuma-Capability",
        "max_ttl_sec": 300,
        "clock_skew_sec": 120,
        "current": {"kid": "k2026-01", "secret": "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8"},
        "previous": null
      }
    },
    "protocol": "vless",
    "tls": 1,
    "tls_settings": {"server_name": "$HOST", "cert_mode": "none"},
    "flow": "",
    "encryption": "mlkem768x25519plus",
    "encryption_settings": {"mode": "native", "rtt": "1rtt", "ticket": "0s", "server_padding": "", "client_padding": "", "private_key": "$PRIVATE", "password": "$PUBLIC"},
    "trusted_x_forwarded_for": [],
    "base_config": {"push_interval": 60, "pull_interval": 60, "node_report_min_traffic": 0, "device_online_min_traffic": 0},
    "routes": []
  },
  "users": {"users": [{"id": 1, "uuid": "$UUID1", "speed_limit": 0, "device_limit": 0}]},
  "alive": {"alive": {}}
}
EOF

python3 "$MOCK" --state "$DIR/state.json" --port "$PANEL" --dir "$DIR" > "$DIR/mock.out" 2>&1 &
MOCK_PID=$!
for _ in $(seq 1 50); do
  if curl -s --max-time 1 "http://127.0.0.1:$PANEL/api/v2/server/config" >/dev/null 2>&1; then
    break
  fi
  sleep 0.1
done
"$NODE" --config "$DIR/config.json" > "$DIR/node.out" 2>&1 &
NODE_PID=$!
cleanup() {
  kill "$NODE_PID" "$MOCK_PID" 2>/dev/null || true
  wait "$NODE_PID" 2>/dev/null || true
  wait "$MOCK_PID" 2>/dev/null || true
}
trap cleanup EXIT

for _ in $(seq 1 50); do
  grep -q "listener started" "$DIR/node.log" 2>/dev/null && break
  sleep 0.2
done
grep -q "listener started" "$DIR/node.log" || fail "node listener did not start"

python3 - "$PORT" "$HOST" "$SCRIPT_DIR" <<'PY'
import base64
import hashlib
import hmac
import os
import socket
import struct
import sys
import time

port = int(sys.argv[1])
host = sys.argv[2]
script_dir = sys.argv[3]
secret = bytes(range(32))
kid = b"k2026-01"
node_id = 10


def b64url(data: bytes) -> str:
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode("ascii")


def make_token(request_host: str, target: str, key: bytes, iat: int, exp: int, nonce: bytes) -> str:
    host_bytes = request_host.encode("ascii")
    target_bytes = target.encode("utf-8")
    payload = b"".join(
        [
            bytes([1, len(kid)]), kid, struct.pack(">I", node_id),
            bytes([3]), b"GET", bytes([3]), b"wss",
            struct.pack(">H", len(host_bytes)), host_bytes,
            struct.pack(">H", len(target_bytes)), target_bytes,
            bytes([len(key)]), key,
            struct.pack(">q", iat), struct.pack(">q", exp),
            bytes([len(nonce)]), nonce,
        ]
    )
    payload_b64 = b64url(payload)
    mac = hmac.new(secret, b"wxmuma-capability/v1\0" + f"v1.{payload_b64}".encode("ascii"), hashlib.sha256).digest()
    return f"v1.{payload_b64}.{b64url(mac)}"


def upgrade(token: str | None, request_host: str = host, target: str = "/cdn-api", key: bytes | None = None, extra_headers: list[str] | None = None):
    key = key or os.urandom(16)
    key_b64 = base64.b64encode(key).decode("ascii")
    lines = [
        f"GET {target} HTTP/1.1",
        f"Host: {request_host}",
        "Connection: Upgrade",
        "Upgrade: websocket",
        "Sec-WebSocket-Version: 13",
        f"Sec-WebSocket-Key: {key_b64}",
    ]
    if token is not None:
        lines.append(f"X-Wxmuma-Capability: {token}")
    if extra_headers:
        lines.extend(extra_headers)
    request = ("\r\n".join(lines) + "\r\n\r\n").encode("ascii")
    with socket.create_connection(("127.0.0.1", port), timeout=5) as sock:
        sock.sendall(request)
        response = b""
        while b"\r\n\r\n" not in response and len(response) < 16384:
            chunk = sock.recv(4096)
            if not chunk:
                break
            response += chunk
    status = response.split(b"\r\n", 1)[0].decode("latin1", errors="replace") if response else ""
    return status, key


def assert_status(label: str, token: str | None, expected: str, **kwargs):
    status, _ = upgrade(token, **kwargs)
    if expected not in status:
        raise SystemExit(f"{label}: expected {expected}, got {status!r}")
    print(f"{label}: {status}")


now = int(time.time())
key = os.urandom(16)
valid = make_token(host, "/cdn-api", key, now, now + 300, os.urandom(16))
assert_status("valid", valid, "101", key=key)

assert_status("missing", None, "404")
assert_status("malformed", "v1.not-base64.bad", "404")

expired_key = os.urandom(16)
expired = make_token(host, "/cdn-api", expired_key, now - 600, now - 400, os.urandom(16))
assert_status("expired", expired, "404", key=expired_key)

wrong_host_key = os.urandom(16)
wrong_host = make_token("other.example.com", "/cdn-api", wrong_host_key, now, now + 300, os.urandom(16))
assert_status("wrong_host", wrong_host, "404", key=wrong_host_key)

wrong_path_key = os.urandom(16)
wrong_path = make_token(host, "/other", wrong_path_key, now, now + 300, os.urandom(16))
assert_status("wrong_path", wrong_path, "404", key=wrong_path_key)

wrong_key = os.urandom(16)
token_for_other_key = make_token(host, "/cdn-api", wrong_key, now, now + 300, os.urandom(16))
assert_status("wrong_websocket_key", token_for_other_key, "404", key=os.urandom(16))

replay_key = os.urandom(16)
replay = make_token(host, "/cdn-api", replay_key, now, now + 300, os.urandom(16))
assert_status("replay_first", replay, "101", key=replay_key)
assert_status("replay_second", replay, "404", key=replay_key)

early_key = os.urandom(16)
early = make_token(host, "/cdn-api", early_key, now, now + 300, os.urandom(16))
status, _ = upgrade(early, key=early_key, extra_headers=["Sec-WebSocket-Protocol: AQID"])
if "101" in status:
    raise SystemExit("required mode accepted early-data request")
print(f"required_early_data: {status}")

print("CAPABILITY_E2E_PASS")
PY

"$PROBE" --url "ws://127.0.0.1:$PORT/cdn-api" --host "$HOST" --uuid "$UUID1" \
  --mode tcp --payload capability-encrypted \
  --encryption "mlkem768x25519plus.native.1rtt.$PUBLIC" \
  --capability-token-file "$DIR/capability.json"

echo "CAPABILITY_ENCRYPTED_E2E_PASS"
