#!/bin/bash
# stream-up XHTTP -> Xray fallback + PROXY v2 -> Rust bridge real-IP test.
set -euo pipefail

DIR=$(mktemp -d /tmp/v2node-xhttp-real-ip.XXXXXX)
SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
BIN=${BIN:-/opt/build-target/debug}
XRAY=${XRAY:-/opt/xray-test/xray}
NODE=$BIN/v2node-rust
GEN=$BIN/gen_x25519
MOCK=$SCRIPT_DIR/mock_panel.py
HTTP=$SCRIPT_DIR/http_echo.py
UUID=$(python3 -c 'import uuid; print(uuid.uuid4())')
MARKER=X-Wxmuma-Edge-Test
BRIDGE_PORT=28410
XHTTP_PORT=28411
SOCKS_A=28412
SOCKS_B=28413
SOCKS_NOMARK=28414
SOCKS_WRONG_UUID=28417
SOCKS_WRONG_ENC=28418
HTTP_PORT=28415
HOLD_PORT=28416
PANEL_PORT=28391
HOST=rust.example
TLS=${TLS:-0}

pids=()
cleanup() {
  for pid in "${pids[@]:-}"; do
    kill "$pid" 2>/dev/null || true
  done
  for pid in "${pids[@]:-}"; do
    wait "$pid" 2>/dev/null || true
  done
  rm -rf "$DIR"
}
trap cleanup EXIT

fail() {
  echo "XHTTP_REAL_IP_FAIL: $*"
  for log in "$DIR"/*.log "$DIR"/*.out; do
    [ -f "$log" ] || continue
    echo "--- $log ---"
    tail -n 100 "$log"
  done
  exit 1
}

keys=$("$GEN")
rust_private=$(printf '%s\n' "$keys" | sed -n 's/^PRIVATE=//p')
rust_public=$(printf '%s\n' "$keys" | sed -n 's/^PUBLIC=//p')
[ -n "$rust_private" ] && [ -n "$rust_public" ] || fail "gen_x25519 failed"
client_encryption="mlkem768x25519plus.native.1rtt.$rust_public"
wrong_keys=$("$GEN")
wrong_public=$(printf '%s\n' "$wrong_keys" | sed -n 's/^PUBLIC=//p')
[ -n "$wrong_public" ] || fail "second gen_x25519 failed"
wrong_encryption="mlkem768x25519plus.native.1rtt.$wrong_public"
wrong_uuid=$(python3 -c 'import uuid; print(uuid.uuid4())')

if [ "$TLS" = 1 ]; then
  openssl req -x509 -newkey rsa:2048 -nodes -keyout "$DIR/key.pem" -out "$DIR/cert.pem" -days 1 -subj "/CN=$HOST" >/dev/null 2>&1 \
    || fail "openssl certificate generation failed"
  cert_sha=$(openssl x509 -in "$DIR/cert.pem" -outform der | sha256sum | awk '{print $1}')
  server_security='"security": "tls", "tlsSettings": {"certificates": [{"certificateFile": "'"$DIR/cert.pem"'", "keyFile": "'"$DIR/key.pem"'"}], "alpn": ["h2"]},'
  client_security='"security": "tls", "tlsSettings": {"serverName": "'"$HOST"'", "pinnedPeerCertSha256": "'"$cert_sha"'", "alpn": ["h2"]},'
else
  server_security='"security": "none",'
  client_security='"security": "none",'
fi

cat > "$DIR/config.json" <<EOF
{
  "Log": {"Level": "debug", "Output": "$DIR/node.log", "Access": "none", "Ansi": false},
  "Nodes": [{"ApiHost": "http://127.0.0.1:$PANEL_PORT", "NodeID": 10, "ApiKey": "test", "Timeout": 5, "RetryCount": 1}],
  "PprofPort": 0,
  "Runtime": {
    "ConfigWatchIntervalSecs": 1,
    "PanelConnectTimeoutSecs": 3,
    "PanelRequestTimeoutSecs": 5,
    "PanelRetryCount": 1,
    "PanelRetryBackoffMs": 100,
    "DefaultPullIntervalSecs": 2,
    "DefaultPushIntervalSecs": 2,
    "WsHandshakeTimeoutSecs": 4,
    "WsMaxHeaderBytes": 8192,
    "WsEarlyDataMaxBytes": 2048,
    "ConnectionIdleTimeoutSecs": 120,
    "DrainTimeoutSecs": 5,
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
    "Http01Bind": "127.0.0.1:0",
    "RenewCheckIntervalSecs": 86400
  }
}
EOF

cat > "$DIR/state.json" <<EOF
{
  "etag": "1",
  "node": {
    "id": 10,
    "listen_ip": "127.0.0.1",
    "server_port": $XHTTP_PORT,
    "network": "xhttp",
    "network_settings": {
      "path": "/xhttp",
      "headers": {"Host": "$HOST"},
      "bridge": {"port": $BRIDGE_PORT, "fallback": true}
    },
    "protocol": "vless",
    "tls": 0,
    "tls_settings": null,
    "flow": "",
    "encryption": "mlkem768x25519plus",
    "encryption_settings": {"mode": "native", "rtt": "1rtt", "ticket": "0s", "server_padding": "", "client_padding": "", "private_key": "$rust_private", "password": "$rust_public"},
    "trusted_x_forwarded_for": [],
    "base_config": {"push_interval": 2, "pull_interval": 2, "node_report_min_traffic": 0, "device_online_min_traffic": 0},
    "routes": []
  },
  "users": {"users": [
    {"id": 1, "uuid": "$UUID", "speed_limit": 0, "device_limit": 1}
  ]},
  "alive": {"alive": {}}
}
EOF

cat > "$DIR/xray-server.json" <<EOF
{
  "log": {"loglevel": "warning"},
  "inbounds": [{
    "tag": "xhttp-in",
    "listen": "127.0.0.1",
    "port": $XHTTP_PORT,
    "protocol": "vless",
    "settings": {
      "clients": [],
      "decryption": "none",
      "fallbacks": [{"dest": "127.0.0.1:$BRIDGE_PORT", "xver": 2}]
    },
    "streamSettings": {
      "network": "xhttp",
      $server_security
      "sockopt": {"trustedXForwardedFor": ["$MARKER"]},
      "xhttpSettings": {"path": "/xhttp", "mode": "stream-up"}
    }
  }],
  "outbounds": [{"protocol": "freedom"}]
}
EOF

write_client() {
  local name=$1 socks=$2 source_ip=$3 with_marker=$4
  local uuid=${5:-$UUID}
  local encryption=${6:-$client_encryption}
  local headers="\"X-Forwarded-For\": \"$source_ip\""
  if [ "$with_marker" = "1" ]; then
    headers="$headers, \"$MARKER\": \"1\""
  fi
  cat > "$DIR/xray-client-$name.json" <<EOF
{
  "log": {"loglevel": "warning"},
  "inbounds": [{"tag": "socks", "listen": "127.0.0.1", "port": $socks, "protocol": "socks", "settings": {"udp": false}}],
  "outbounds": [{
    "protocol": "vless",
    "settings": {"vnext": [{"address": "127.0.0.1", "port": $XHTTP_PORT, "users": [{"id": "$uuid", "encryption": "$encryption"}]}]},
    "streamSettings": {"network": "xhttp", $client_security "xhttpSettings": {"path": "/xhttp", "mode": "stream-up", "headers": {$headers}}}
  }]
}
EOF
}

write_client A "$SOCKS_A" "203.0.113.10" 1
write_client B "$SOCKS_B" "203.0.113.11" 1
write_client NOMARK "$SOCKS_NOMARK" "203.0.113.12" 0
write_client WRONG_UUID "$SOCKS_WRONG_UUID" "203.0.113.13" 1 "$wrong_uuid" "$client_encryption"
write_client WRONG_ENC "$SOCKS_WRONG_ENC" "203.0.113.14" 1 "$UUID" "$wrong_encryption"

"$XRAY" run -test -c "$DIR/xray-server.json" >/dev/null || fail "xray server config invalid"
for name in A B NOMARK WRONG_UUID WRONG_ENC; do
  "$XRAY" run -test -c "$DIR/xray-client-$name.json" >/dev/null || fail "xray client $name config invalid"
done

python3 "$MOCK" --state "$DIR/state.json" --port "$PANEL_PORT" --dir "$DIR" > "$DIR/mock.out" 2>&1 &
pids+=($!)
for _ in $(seq 1 50); do
  curl -s --max-time 1 "http://127.0.0.1:$PANEL_PORT/api/v2/server/config" >/dev/null 2>&1 && break
  sleep 0.1
done

python3 "$HTTP" "$HTTP_PORT" > "$DIR/http.out" 2>&1 &
pids+=($!)

python3 - "$HOLD_PORT" > "$DIR/hold-server.out" 2>&1 <<'PY' &
import socket, sys, threading, time

server = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
server.bind(("127.0.0.1", int(sys.argv[1])))
server.listen()

def handle(client):
    try:
        client.recv(64)
        client.sendall(b"pong")
        time.sleep(60)
    finally:
        client.close()

while True:
    conn, _ = server.accept()
    threading.Thread(target=handle, args=(conn,), daemon=True).start()
PY
pids+=($!)

"$NODE" --config "$DIR/config.json" > "$DIR/node.out" 2>&1 &
rust_pid=$!
pids+=($rust_pid)
for _ in $(seq 1 60); do
  grep -q "XHTTP bridge listener started" "$DIR/node.log" 2>/dev/null && break
  sleep 0.2
done
grep -q "VLESS encryption enabled" "$DIR/node.log" || fail "Rust encryption not enabled"
grep -q "XHTTP bridge listener started" "$DIR/node.log" || fail "Rust bridge listener not started"

"$XRAY" run -c "$DIR/xray-server.json" > "$DIR/xray-server.out" 2>&1 &
xray_server_pid=$!
pids+=($xray_server_pid)
for _ in $(seq 1 60); do
  if python3 -c "import socket; socket.create_connection(('127.0.0.1', $XHTTP_PORT), 0.2).close()" 2>/dev/null; then
    break
  fi
  sleep 0.1
done
python3 -c "import socket; socket.create_connection(('127.0.0.1', $XHTTP_PORT), 0.2).close()" 2>/dev/null \
  || fail "xray xhttp inbound did not start"

for name in A B NOMARK WRONG_UUID WRONG_ENC; do
  socks_var="SOCKS_$name"
  socks=${!socks_var}
  "$XRAY" run -c "$DIR/xray-client-$name.json" > "$DIR/xray-client-$name.out" 2>&1 &
  pids+=($!)
  for _ in $(seq 1 60); do
    if python3 -c "import socket; socket.create_connection(('127.0.0.1', $socks), 0.2).close()" 2>/dev/null; then
      break
    fi
    sleep 0.1
  done
  python3 -c "import socket; socket.create_connection(('127.0.0.1', $socks), 0.2).close()" 2>/dev/null \
    || fail "socks listener $socks did not start"
done

expect_fail() {
  local socks=$1
  local label=$2
  if curl -s --max-time 8 --socks5-hostname "127.0.0.1:$socks" "http://127.0.0.1:$HTTP_PORT/" -o "$DIR/fail-$label.bin"; then
    fail "unexpected success: $label"
  fi
  echo "NEGATIVE_OK $label"
}

expect_fail "$SOCKS_WRONG_UUID" wrong-uuid
expect_fail "$SOCKS_WRONG_ENC" wrong-encryption

python3 -c "open('$DIR/expect-get','wb').write(b'x'*200000+b'END')"
curl -s --max-time 30 --socks5-hostname "127.0.0.1:$SOCKS_A" "http://127.0.0.1:$HTTP_PORT/" -o "$DIR/get-A.bin" \
  || fail "GET through A failed"
cmp -s "$DIR/expect-get" "$DIR/get-A.bin" || fail "GET body mismatch for A"

sleep 4
grep -q "203.0.113.10" "$DIR/reports.log" || fail "real client IP not reported"
if grep -q "127.0.0.1" "$DIR/reports.log"; then
  fail "loopback IP was reported as an online device"
fi
echo "XHTTP_REAL_IP_REPORT_OK"

kill "$xray_server_pid" 2>/dev/null || true
wait "$xray_server_pid" 2>/dev/null || true
"$XRAY" run -c "$DIR/xray-server.json" > "$DIR/xray-server-restart.out" 2>&1 &
xray_server_pid=$!
pids+=($xray_server_pid)
for _ in $(seq 1 100); do
  python3 -c "import socket; socket.create_connection(('127.0.0.1', $XHTTP_PORT), 0.2).close()" 2>/dev/null && break
  sleep 0.1
done
python3 -c "import socket; socket.create_connection(('127.0.0.1', $XHTTP_PORT), 0.2).close()" 2>/dev/null \
  || fail "xray xhttp inbound did not restart"
curl -s --max-time 30 --socks5-hostname "127.0.0.1:$SOCKS_A" "http://127.0.0.1:$HTTP_PORT/" -o "$DIR/get-restart.bin" \
  || fail "GET after Xray restart failed"
cmp -s "$DIR/expect-get" "$DIR/get-restart.bin" || fail "GET after Xray restart mismatch"
echo "XHTTP_REAL_IP_XRAY_RESTART_OK"

kill -9 "$rust_pid" 2>/dev/null || true
wait "$rust_pid" 2>/dev/null || true
"$NODE" --config "$DIR/config.json" >> "$DIR/node.out" 2>&1 &
rust_pid=$!
pids+=($rust_pid)
for _ in $(seq 1 100); do
  python3 -c "import socket; socket.create_connection(('127.0.0.1', $BRIDGE_PORT), 0.2).close()" 2>/dev/null && break
  sleep 0.1
done
python3 -c "import socket; socket.create_connection(('127.0.0.1', $BRIDGE_PORT), 0.2).close()" 2>/dev/null \
  || fail "Rust bridge did not restart"
curl -s --max-time 30 --socks5-hostname "127.0.0.1:$SOCKS_A" "http://127.0.0.1:$HTTP_PORT/" -o "$DIR/get-rust-restart.bin" \
  || fail "GET after Rust restart failed"
cmp -s "$DIR/expect-get" "$DIR/get-rust-restart.bin" || fail "GET after Rust restart mismatch"
echo "XHTTP_REAL_IP_RUST_RESTART_OK"

python3 - "$SOCKS_A" "$HOLD_PORT" "$DIR/hold-ready" "$DIR/hold-closed" > "$DIR/hold-client.out" 2>&1 <<'PY' &
import socket, struct, sys, time

socks_port, target_port, ready, closed = int(sys.argv[1]), int(sys.argv[2]), sys.argv[3], sys.argv[4]
client = socket.create_connection(("127.0.0.1", socks_port), timeout=10)
client.sendall(b"\x05\x01\x00")
assert client.recv(2) == b"\x05\x00"
client.sendall(b"\x05\x01\x00\x01" + socket.inet_aton("127.0.0.1") + struct.pack(">H", target_port))
reply = client.recv(10)
assert reply[:2] == b"\x05\x00", reply
client.sendall(b"hold-open")
assert client.recv(4) == b"pong"
open(ready, "w").close()
client.settimeout(20)
start = time.time()
try:
    data = client.recv(1)
except (socket.timeout, ConnectionResetError):
    data = b""
assert data == b"", data
elapsed = time.time() - start
with open(closed, "w", encoding="utf-8") as handle:
    handle.write(str(int(time.time() * 1000)))
print("ACTIVE_SESSION_CLOSED", round(elapsed, 2))
PY
pids+=($!)
for _ in $(seq 1 100); do
  [ -f "$DIR/hold-ready" ] && break
  sleep 0.1
done
[ -f "$DIR/hold-ready" ] || fail "hold connection did not become ready"

python3 - "$DIR/state.json" <<'PY'
import json, os, sys
path = sys.argv[1]
data = json.load(open(path, encoding="utf-8"))
data["etag"] = "2"
data["alive"] = {"alive": {"1": 1}}
tmp = path + ".tmp"
with open(tmp, "w", encoding="utf-8") as handle:
    json.dump(data, handle, separators=(",", ":"))
os.replace(tmp, path)
PY
sleep 4

if curl -s --max-time 8 --socks5-hostname "127.0.0.1:$SOCKS_B" "http://127.0.0.1:$HTTP_PORT/" -o "$DIR/fail-B.bin"; then
  fail "device limit did not reject a second IP"
fi
echo "XHTTP_REAL_IP_DEVICE_LIMIT_OK"

curl -s --max-time 20 --socks5-hostname "127.0.0.1:$SOCKS_A" "http://127.0.0.1:$HTTP_PORT/" -o "$DIR/get-A2.bin" \
  || fail "same-IP request was rejected"
cmp -s "$DIR/expect-get" "$DIR/get-A2.bin" || fail "same-IP body mismatch"
echo "XHTTP_REAL_IP_SAME_IP_OK"

if curl -s --max-time 8 --socks5-hostname "127.0.0.1:$SOCKS_NOMARK" "http://127.0.0.1:$HTTP_PORT/" -o "$DIR/fail-nomark.bin"; then
  fail "request without trusted marker was accepted"
fi
echo "XHTTP_REAL_IP_FAIL_CLOSED_OK"

revoke_ms=$(date +%s%3N)
python3 - "$DIR/state.json" <<'PY'
import json, os, sys
path = sys.argv[1]
data = json.load(open(path, encoding="utf-8"))
data["etag"] = "3"
data["users"] = {"users": []}
tmp = path + ".tmp"
with open(tmp, "w", encoding="utf-8") as handle:
    json.dump(data, handle, separators=(",", ":"))
os.replace(tmp, path)
PY
for _ in $(seq 1 200); do
  [ -f "$DIR/hold-closed" ] && break
  sleep 0.1
done
[ -f "$DIR/hold-closed" ] || fail "active session was not closed after user removal"
grep -q "ACTIVE_SESSION_CLOSED" "$DIR/hold-client.out" || fail "active close was not observed"
close_ms=$(cat "$DIR/hold-closed")
close_delay=$((close_ms - revoke_ms))
[ "$close_delay" -ge 0 ] || fail "invalid active close timestamp"
[ "$close_delay" -lt 10000 ] || fail "active close too slow: ${close_delay}ms"
echo "XHTTP_REAL_IP_ACTIVE_CLOSE_OK ${close_delay}ms"

if curl -s --max-time 8 --socks5-hostname "127.0.0.1:$SOCKS_A" "http://127.0.0.1:$HTTP_PORT/" -o "$DIR/fail-revoked.bin"; then
  fail "revoked user was still accepted"
fi
echo "XHTTP_REAL_IP_REVOKE_OK"

python3 - "$DIR/reports.log" <<'PY'
import json
import sys

lines = [line for line in open(sys.argv[1], encoding="utf-8") if line.startswith("/api/v1/server/UniProxy/push ")]
assert lines, "no traffic push"
upload = 0
download = 0
for line in lines:
    payload = json.loads(line.split(" ", 1)[1])
    for uid, (up, down) in payload.items():
        if uid == "1":
            upload += up
            download += down
assert upload > 0 and download > 0, (upload, download)
print("XHTTP_REAL_IP_ACCOUNTING_OK", upload, download)
PY

echo "XHTTP_REAL_IP_PASS mode=stream-up tls=$TLS dir=$DIR"
