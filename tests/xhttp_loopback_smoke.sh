#!/bin/bash
set -euo pipefail

DIR=$(mktemp -d /tmp/v2node-xhttp-loopback.XXXXXX)
SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
BIN=${BIN:-/opt/build-target/debug}
XRAY=${XRAY:-/opt/xray-test/xray}
NODE=$BIN/v2node-rust
GEN=$BIN/gen_x25519
MOCK=$SCRIPT_DIR/mock_panel.py
HTTP=$SCRIPT_DIR/http_echo.py
UUID=88888888-8888-8888-8888-888888888888
RUST_PORT=21010
XHTTP_PORT=21011
SOCKS_PORT=21012
HTTP_PORT=21013
UDP_PORT=21014
PANEL_PORT=28090
HOST=rust.example
MODE=${MODE:-packet-up}
SKIP_UDP=${SKIP_UDP:-0}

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
  echo "XHTTP_LOOPBACK_FAIL: $*"
  for log in "$DIR"/*.log "$DIR"/*.out; do
    [ -f "$log" ] || continue
    echo "--- $log ---"
    tail -n 80 "$log"
  done
  exit 1
}

keys=$("$GEN")
private=$(printf '%s\n' "$keys" | sed -n 's/^PRIVATE=//p')
public=$(printf '%s\n' "$keys" | sed -n 's/^PUBLIC=//p')
[ -n "$private" ] && [ -n "$public" ] || fail "gen_x25519 failed"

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
    "server_port": $RUST_PORT,
    "network": "ws",
    "network_settings": {"path": "/rust-ws", "headers": {"Host": "$HOST"}},
    "protocol": "vless",
    "tls": 0,
    "tls_settings": null,
    "flow": "",
    "encryption": "mlkem768x25519plus",
    "encryption_settings": {"mode": "native", "rtt": "1rtt", "ticket": "0s", "server_padding": "", "client_padding": "", "private_key": "$private", "password": "$public"},
    "trusted_x_forwarded_for": ["X-Forwarded-For"],
    "base_config": {"push_interval": 2, "pull_interval": 2, "node_report_min_traffic": 0, "device_online_min_traffic": 0},
    "routes": []
  },
  "users": {"users": [{"id": 1, "uuid": "$UUID", "speed_limit": 0, "device_limit": 0}]},
  "alive": {"alive": {}}
}
EOF

enc="mlkem768x25519plus.native.1rtt.$public"
cat > "$DIR/xray-server.json" <<EOF
{
  "log": {"loglevel": "debug"},
  "inbounds": [{
    "tag": "xhttp-in",
    "listen": "127.0.0.1",
    "port": $XHTTP_PORT,
    "protocol": "vless",
    "settings": {"clients": [{"id": "$UUID", "flow": ""}], "decryption": "none"},
    "streamSettings": {"network": "xhttp", "security": "none", "xhttpSettings": {"path": "/xhttp", "mode": "$MODE"}}
  }],
  "outbounds": [{
    "tag": "rust-ws-out",
    "protocol": "vless",
    "settings": {"vnext": [{"address": "127.0.0.1", "port": $RUST_PORT, "users": [{"id": "$UUID", "encryption": "$enc", "level": 0}]}]},
    "streamSettings": {"network": "ws", "security": "none", "wsSettings": {"path": "/rust-ws", "headers": {"Host": "$HOST", "X-Forwarded-For": "203.0.113.7"}}}
  }]
}
EOF

cat > "$DIR/xray-client.json" <<EOF
{
  "log": {"loglevel": "debug"},
  "inbounds": [{"tag": "socks", "listen": "127.0.0.1", "port": $SOCKS_PORT, "protocol": "socks", "settings": {"udp": true}}],
  "outbounds": [{
    "tag": "xhttp-out",
    "protocol": "vless",
    "mux": {"enabled": false},
    "settings": {"vnext": [{"address": "127.0.0.1", "port": $XHTTP_PORT, "users": [{"id": "$UUID", "encryption": "none", "level": 0}]}]},
    "streamSettings": {"network": "xhttp", "security": "none", "xhttpSettings": {"path": "/xhttp", "mode": "$MODE"}}
  }]
}
EOF

"$XRAY" run -test -c "$DIR/xray-server.json" >/dev/null
"$XRAY" run -test -c "$DIR/xray-client.json" >/dev/null

python3 "$MOCK" --state "$DIR/state.json" --port "$PANEL_PORT" --dir "$DIR" > "$DIR/mock.out" 2>&1 &
pids+=($!)
for _ in $(seq 1 50); do
  curl -s --max-time 1 "http://127.0.0.1:$PANEL_PORT/api/v2/server/config" >/dev/null 2>&1 && break
  sleep 0.1
done

python3 "$HTTP" "$HTTP_PORT" > "$DIR/http.out" 2>&1 &
pids+=($!)

python3 - "$UDP_PORT" > "$DIR/udp.out" 2>&1 <<'PY' &
import socket, sys
port = int(sys.argv[1])
sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
sock.bind(("127.0.0.1", port))
while True:
    data, peer = sock.recvfrom(65535)
    sock.sendto(data, peer)
PY
pids+=($!)

"$NODE" --config "$DIR/config.json" > "$DIR/node.out" 2>&1 &
pids+=($!)
for _ in $(seq 1 60); do
  grep -q "listener started" "$DIR/node.log" 2>/dev/null && break
  sleep 0.2
done
grep -q "VLESS encryption enabled" "$DIR/node.log" || fail "Rust encryption not enabled"
grep -q "listener started" "$DIR/node.log" || fail "Rust listener not started"

"$XRAY" run -c "$DIR/xray-server.json" > "$DIR/xray-server.out" 2>&1 &
pids+=($!)
"$XRAY" run -c "$DIR/xray-client.json" > "$DIR/xray-client.out" 2>&1 &
pids+=($!)
for _ in $(seq 1 60); do
  if python3 -c "import socket; socket.create_connection(('127.0.0.1', $SOCKS_PORT), 0.2).close()" 2>/dev/null; then
    break
  fi
  sleep 0.1
done

python3 -c "open('$DIR/expect-get','wb').write(b'x'*200000+b'END')"
curl -s --max-time 30 --socks5-hostname "127.0.0.1:$SOCKS_PORT" "http://127.0.0.1:$HTTP_PORT/" -o "$DIR/get.bin" || fail "GET through XHTTP failed"
cmp -s "$DIR/expect-get" "$DIR/get.bin" || fail "GET body mismatch"
head -c 100000 /dev/urandom > "$DIR/post.bin"
digest=$(curl -s --max-time 30 --socks5-hostname "127.0.0.1:$SOCKS_PORT" --data-binary "@$DIR/post.bin" "http://127.0.0.1:$HTTP_PORT/upload" || true)
expected=$(sha256sum "$DIR/post.bin" | awk '{print $1}')
[ "$digest" = "$expected" ] || fail "POST digest mismatch"

if [ "$SKIP_UDP" != 1 ]; then
  python3 - "$SOCKS_PORT" "$UDP_PORT" <<'PY'
import socket, struct, sys
socks_port, target_port = map(int, sys.argv[1:])
tcp = socket.create_connection(("127.0.0.1", socks_port), timeout=5)
tcp.sendall(b"\x05\x01\x00")
assert tcp.recv(2) == b"\x05\x00"
tcp.sendall(b"\x05\x03\x00\x01\x00\x00\x00\x00\x00\x00")
reply = tcp.recv(10)
assert reply[:2] == b"\x05\x00", reply
relay = socket.inet_ntoa(reply[4:8])
relay_port = struct.unpack(">H", reply[8:10])[0]
udp = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
udp.settimeout(5)
packet = b"\x00\x00\x00\x01" + socket.inet_aton("127.0.0.1") + struct.pack(">H", target_port) + b"xhttp-udp"
udp.sendto(packet, (relay, relay_port))
data, _ = udp.recvfrom(65535)
assert data.endswith(b"xhttp-udp"), data
print("XHTTP_UDP_OK", len(data))
PY
fi

sleep 3
grep -q "203.0.113.7" "$DIR/reports.log" || fail "forwarded client IP missing from reports"
grep -q '/api/v1/server/UniProxy/push ' "$DIR/reports.log" || fail "traffic report missing"
echo "XHTTP_LOOPBACK_SMOKE_PASS mode=$MODE udp=$([ "$SKIP_UDP" = 1 ] && echo skipped || echo pass) dir=$DIR"
