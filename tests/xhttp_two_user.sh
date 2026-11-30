#!/bin/bash
# Two-user VLESS XHTTP -> Xray -> Rust bridge loopback test.
set -euo pipefail

DIR=$(mktemp -d /tmp/v2node-xhttp-two-user.XXXXXX)
SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
BIN=${BIN:-/opt/build-target/debug}
XRAY=${XRAY:-/opt/xray-test/xray}
NODE=$BIN/v2node-rust
GEN=$BIN/gen_x25519
MOCK=$SCRIPT_DIR/mock_panel.py
HTTP=$SCRIPT_DIR/http_echo.py
UUID1=11111111-1111-1111-1111-111111111111
UUID2=22222222-2222-2222-2222-222222222222
UUID3=33333333-3333-3333-3333-333333333333
BRIDGE_PORT=22010
XHTTP_PORT=22011
API_PORT=22100
SOCKS_A=22012
SOCKS_B=22013
SOCKS_WRONG_UUID=22015
SOCKS_WRONG_ENC=22016
SOCKS_WRONG_PATH=22017
HTTP_PORT=22014
HOLD_PORT=22018
PANEL_PORT=28091
HOST=rust.example
MODE=${MODE:-packet-up}

pids=()
cleanup() {
  for pid in "${pids[@]:-}"; do
    kill "$pid" 2>/dev/null || true
  done
  for pid in "${pids[@]:-}"; do
    wait "$pid" 2>/dev/null || true
  done
}
trap cleanup EXIT

fail() {
  echo "XHTTP_TWO_USER_FAIL: $*"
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

external=$("$XRAY" vlessenc)
xray_decryption=$(printf '%s\n' "$external" | sed -n 's/^"decryption": "\(.*\)"$/\1/p' | head -n 1)
xray_encryption=$(printf '%s\n' "$external" | sed -n 's/^"encryption": "\(.*\)"$/\1/p' | head -n 1)
[ -n "$xray_decryption" ] && [ -n "$xray_encryption" ] || fail "xray vlessenc failed"

wrong_external=$("$XRAY" vlessenc)
wrong_encryption=$(printf '%s\n' "$wrong_external" | sed -n 's/^"encryption": "\(.*\)"$/\1/p' | head -n 1)
[ -n "$wrong_encryption" ] || fail "second xray vlessenc failed"
rust_encryption="mlkem768x25519plus.native.1rtt.$rust_public"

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
      "bridge": {"port": $BRIDGE_PORT},
      "xray": {"api_endpoint": "http://127.0.0.1:$API_PORT", "inbound_tag": "xhttp-in"}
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
    {"id": 1, "uuid": "$UUID1", "speed_limit": 0, "device_limit": 0},
    {"id": 2, "uuid": "$UUID2", "speed_limit": 0, "device_limit": 0}
  ]},
  "alive": {"alive": {}}
}
EOF

cat > "$DIR/xray-server.json" <<EOF
{
  "log": {"loglevel": "debug"},
  "api": {"tag": "api", "services": ["HandlerService", "RoutingService"]},
  "inbounds": [
    {
      "tag": "api",
      "listen": "127.0.0.1",
      "port": $API_PORT,
      "protocol": "tunnel",
      "settings": {"rewriteAddress": "127.0.0.1"}
    },
    {
      "tag": "xhttp-in",
      "listen": "127.0.0.1",
      "port": $XHTTP_PORT,
      "protocol": "vless",
      "settings": {
        "clients": [],
        "decryption": "$xray_decryption"
      },
      "streamSettings": {"network": "xhttp", "security": "none", "xhttpSettings": {"path": "/xhttp", "mode": "$MODE"}}
    }
  ],
  "outbounds": [{"tag": "direct", "protocol": "freedom"}],
  "routing": {"rules": [
    {"type": "field", "inboundTag": ["api"], "outboundTag": "api"}
  ]}
}
EOF

for spec in "A $SOCKS_A $UUID1" "B $SOCKS_B $UUID2"; do
  set -- $spec
  name=$1
  socks=$2
  uuid=$3
  cat > "$DIR/xray-client-$name.json" <<EOF
{
  "log": {"loglevel": "debug"},
  "inbounds": [{"tag": "socks", "listen": "127.0.0.1", "port": $socks, "protocol": "socks", "settings": {"udp": false}}],
  "outbounds": [{
    "tag": "xhttp-out",
    "protocol": "vless",
    "mux": {"enabled": false},
    "settings": {"vnext": [{"address": "127.0.0.1", "port": $XHTTP_PORT, "users": [{"id": "$uuid", "encryption": "$xray_encryption", "level": 0}]}]},
    "streamSettings": {"network": "xhttp", "security": "none", "xhttpSettings": {"path": "/xhttp", "mode": "$MODE"}}
  }]
}
EOF
done

write_negative_client() {
  local name=$1
  local socks=$2
  local uuid=$3
  local encryption=$4
  local path=$5
  cat > "$DIR/xray-client-$name.json" <<EOF
{
  "log": {"loglevel": "debug"},
  "inbounds": [{"tag": "socks", "listen": "127.0.0.1", "port": $socks, "protocol": "socks", "settings": {"udp": false}}],
  "outbounds": [{
    "tag": "xhttp-out",
    "protocol": "vless",
    "mux": {"enabled": false},
    "settings": {"vnext": [{"address": "127.0.0.1", "port": $XHTTP_PORT, "users": [{"id": "$uuid", "encryption": "$encryption", "level": 0}]}]},
    "streamSettings": {"network": "xhttp", "security": "none", "xhttpSettings": {"path": "$path", "mode": "$MODE"}}
  }]
}
EOF
}

write_negative_client "wrong-uuid" "$SOCKS_WRONG_UUID" "$UUID3" "$xray_encryption" "/xhttp"
write_negative_client "wrong-encryption" "$SOCKS_WRONG_ENC" "$UUID1" "$wrong_encryption" "/xhttp"
write_negative_client "wrong-path" "$SOCKS_WRONG_PATH" "$UUID1" "$xray_encryption" "/wrong"

"$XRAY" run -test -c "$DIR/xray-server.json" >/dev/null || fail "xray server config invalid"
"$XRAY" run -test -c "$DIR/xray-client-A.json" >/dev/null || fail "xray client A config invalid"
"$XRAY" run -test -c "$DIR/xray-client-B.json" >/dev/null || fail "xray client B config invalid"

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
port = int(sys.argv[1])
server = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
server.bind(("127.0.0.1", port))
server.listen()
while True:
    conn, _ = server.accept()
    def handle(client):
        try:
            client.recv(64)
            client.sendall(b"pong")
            time.sleep(60)
        finally:
            client.close()
    threading.Thread(target=handle, args=(conn,), daemon=True).start()
PY
pids+=($!)

"$XRAY" run -c "$DIR/xray-server.json" > "$DIR/xray-server.out" 2>&1 &
xray_server_pid=$!
pids+=($xray_server_pid)
for _ in $(seq 1 60); do
  if python3 -c "import socket; socket.create_connection(('127.0.0.1', $API_PORT), 0.2).close()" 2>/dev/null \
     && python3 -c "import socket; socket.create_connection(('127.0.0.1', $XHTTP_PORT), 0.2).close()" 2>/dev/null; then
    break
  fi
  sleep 0.1
done
python3 -c "import socket; socket.create_connection(('127.0.0.1', $API_PORT), 0.2).close()" 2>/dev/null || fail "xray api did not start"
python3 -c "import socket; socket.create_connection(('127.0.0.1', $XHTTP_PORT), 0.2).close()" 2>/dev/null || fail "xray xhttp inbound did not start"

"$NODE" --config "$DIR/config.json" > "$DIR/node.out" 2>&1 &
pids+=($!)
for _ in $(seq 1 60); do
  grep -q "XHTTP bridge listener started" "$DIR/node.log" 2>/dev/null && break
  sleep 0.2
done
grep -q "VLESS encryption enabled" "$DIR/node.log" || fail "Rust encryption not enabled"
grep -q "XHTTP bridge listener started" "$DIR/node.log" || fail "Rust bridge listener not started"

"$XRAY" run -c "$DIR/xray-client-A.json" > "$DIR/xray-client-A.out" 2>&1 &
pids+=($!)
"$XRAY" run -c "$DIR/xray-client-B.json" > "$DIR/xray-client-B.out" 2>&1 &
pids+=($!)
"$XRAY" run -c "$DIR/xray-client-wrong-uuid.json" > "$DIR/xray-client-wrong-uuid.out" 2>&1 &
pids+=($!)
"$XRAY" run -c "$DIR/xray-client-wrong-encryption.json" > "$DIR/xray-client-wrong-encryption.out" 2>&1 &
pids+=($!)
"$XRAY" run -c "$DIR/xray-client-wrong-path.json" > "$DIR/xray-client-wrong-path.out" 2>&1 &
pids+=($!)

for port in "$SOCKS_A" "$SOCKS_B" "$SOCKS_WRONG_UUID" "$SOCKS_WRONG_ENC" "$SOCKS_WRONG_PATH"; do
  for _ in $(seq 1 60); do
    if python3 -c "import socket; socket.create_connection(('127.0.0.1', $port), 0.2).close()" 2>/dev/null; then
      break
    fi
    sleep 0.1
  done
  python3 -c "import socket; socket.create_connection(('127.0.0.1', $port), 0.2).close()" 2>/dev/null \
    || fail "socks listener $port did not start"
done

python3 -c "open('$DIR/expect-get','wb').write(b'x'*200000+b'END')"
for spec in "A $SOCKS_A" "B $SOCKS_B"; do
  set -- $spec
  name=$1
  socks=$2
  curl -s --max-time 30 --socks5-hostname "127.0.0.1:$socks" "http://127.0.0.1:$HTTP_PORT/" -o "$DIR/get-$name.bin" || fail "GET through $name failed"
  cmp -s "$DIR/expect-get" "$DIR/get-$name.bin" || fail "GET body mismatch for $name"
done

head -c 100000 /dev/urandom > "$DIR/post.bin"
digest=$(curl -s --max-time 30 --socks5-hostname "127.0.0.1:$SOCKS_A" --data-binary "@$DIR/post.bin" "http://127.0.0.1:$HTTP_PORT/upload" || true)
expected=$(sha256sum "$DIR/post.bin" | awk '{print $1}')
[ "$digest" = "$expected" ] || fail "POST digest mismatch"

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
expect_fail "$SOCKS_WRONG_PATH" wrong-path

echo "Restarting Xray sidecar to verify rebuild"
kill "$xray_server_pid"
wait "$xray_server_pid" 2>/dev/null || true
"$XRAY" run -c "$DIR/xray-server.json" > "$DIR/xray-server-restart.out" 2>&1 &
xray_server_pid=$!
pids+=($xray_server_pid)
for _ in $(seq 1 100); do
  if python3 -c "import socket; socket.create_connection(('127.0.0.1', $API_PORT), 0.2).close()" 2>/dev/null \
     && python3 -c "import socket; socket.create_connection(('127.0.0.1', $XHTTP_PORT), 0.2).close()" 2>/dev/null; then
    break
  fi
  sleep 0.1
done
for _ in $(seq 1 100); do
  grep -q "xray inbound user set differs; rebuilding" "$DIR/node.log" && break
  sleep 0.2
done
grep -q "xray inbound user set differs; rebuilding" "$DIR/node.log" || fail "Rust did not rebuild after Xray restart"
sleep 2
for spec in "A $SOCKS_A" "B $SOCKS_B"; do
  set -- $spec
  name=$1
  socks=$2
  ok=0
  for _ in $(seq 1 5); do
    if curl -s --max-time 30 --socks5-hostname "127.0.0.1:$socks" "http://127.0.0.1:$HTTP_PORT/" -o "$DIR/get-restart-$name.bin"; then
      ok=1
      break
    fi
    sleep 1
  done
  [ "$ok" = 1 ] || fail "GET after Xray restart failed for $name"
  cmp -s "$DIR/expect-get" "$DIR/get-restart-$name.bin" || fail "GET after Xray restart mismatch for $name"
done
echo "XHTTP_RESTART_REBUILD_OK"

sleep 4
python3 - "$DIR/reports.log" <<'PY'
import json
import sys

lines = [
    line
    for line in open(sys.argv[1], encoding="utf-8")
    if line.startswith("/api/v1/server/UniProxy/push ")
]
assert lines, "no traffic push"
data = {}
for line in lines:
    payload = json.loads(line.split(" ", 1)[1])
    for uid, (upload, download) in payload.items():
        previous = data.get(uid, (0, 0))
        data[uid] = (previous[0] + upload, previous[1] + download)
for uid in ("1", "2"):
    assert uid in data, f"user {uid} traffic missing: {data}"
    upload, download = data[uid]
    assert upload > 0 and download > 0, f"user {uid} traffic incomplete: {data[uid]}"
print("XHTTP_TWO_USER_ACCOUNTING_OK", data)
PY
grep -q "user=1" "$DIR/node.log" || fail "user 1 never reached the Rust bridge"
grep -q "user=2" "$DIR/node.log" || fail "user 2 never reached the Rust bridge"

python3 - "$SOCKS_B" "$HOLD_PORT" "$DIR/hold-ready" > "$DIR/hold-client.out" 2>&1 <<'PY' &
import socket, struct, sys, time
socks_port, target_port, ready = int(sys.argv[1]), int(sys.argv[2]), sys.argv[3]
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
elapsed = time.time() - start
assert data == b"", data
print("ACTIVE_SESSION_CLOSED", round(elapsed, 2))
PY
hold_pid=$!
for _ in $(seq 1 100); do
  [ -f "$DIR/hold-ready" ] && break
  sleep 0.1
done
[ -f "$DIR/hold-ready" ] || fail "active session did not establish"

python3 - "$DIR/state.json" <<'PY'
import json
import sys

path = sys.argv[1]
state = json.load(open(path, encoding="utf-8"))
state["users"]["users"] = [u for u in state["users"]["users"] if u["id"] != 2]
state["etag"] = str(int(state.get("etag", "1")) + 1)
json.dump(state, open(path, "w", encoding="utf-8"))
PY
for _ in $(seq 1 200); do
  kill -0 "$hold_pid" 2>/dev/null || break
  sleep 0.1
done
if kill -0 "$hold_pid" 2>/dev/null; then
  kill "$hold_pid" 2>/dev/null || true
  fail "active session was not closed after revocation"
fi
set +e
wait "$hold_pid"
hold_code=$?
set -e
[ "$hold_code" = 0 ] || fail "active session close client failed"
grep -q "ACTIVE_SESSION_CLOSED" "$DIR/hold-client.out" || fail "active session close not observed"
cat "$DIR/hold-client.out"
sleep 1
expect_fail "$SOCKS_B" user-2-revoked
echo "XHTTP_TWO_USER_PASS mode=$MODE dir=$DIR"
