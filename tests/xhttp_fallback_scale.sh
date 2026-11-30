#!/bin/bash
# Scale test for Xray fallback + Rust Bridge (no per-user Xray objects).
set -euo pipefail

DIR=$(mktemp -d /tmp/v2node-xhttp-fallback-scale.XXXXXX)
SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
BIN=${BIN:-/opt/build-target/debug}
XRAY=${XRAY:-/opt/xray-test/xray}
NODE=$BIN/v2node-rust
MOCK=$SCRIPT_DIR/mock_panel.py
HTTP=$SCRIPT_DIR/http_echo.py
LEVELS=${LEVELS:-"100 1000 5000"}
MARKER=X-Wxmuma-Edge-Scale
PANEL_PORT=28790
BRIDGE_PORT=28710
XHTTP_PORT=28711
SOCKS_FIRST=28712
SOCKS_LAST=28713
HTTP_PORT=28715
HOST=rust.example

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
  echo "XHTTP_FALLBACK_SCALE_FAIL: $*"
  for log in "$DIR"/*/*.log "$DIR"/*/*.out; do
    [ -f "$log" ] || continue
    echo "--- $log ---"
    tail -n 80 "$log"
  done
  exit 1
}

write_client() {
  local file=$1 socks=$2 uuid=$3
  cat > "$file" <<EOF
{
  "log": {"loglevel": "warning"},
  "inbounds": [{"tag": "socks", "listen": "127.0.0.1", "port": $socks, "protocol": "socks", "settings": {"udp": false}}],
  "outbounds": [{
    "protocol": "vless",
    "settings": {"vnext": [{"address": "127.0.0.1", "port": $XHTTP_PORT, "users": [{"id": "$uuid", "encryption": "none"}]}]},
    "streamSettings": {"network": "xhttp", "security": "none", "xhttpSettings": {"path": "/xhttp", "mode": "stream-up", "headers": {"X-Forwarded-For": "203.0.113.20", "$MARKER": "1"}}}
  }]
}
EOF
}

run_level() {
  local level=$1
  local dir="$DIR/$level"
  mkdir -p "$dir"
  pids=()

  python3 - "$level" "$dir/state.json" "$dir/uuids.txt" <<'PY'
import json
import sys
import uuid

count = int(sys.argv[1])
state_path = sys.argv[2]
uuid_path = sys.argv[3]
users = []
uuids = []
for index in range(count):
    value = str(uuid.UUID(int=index + 1))
    uuids.append(value)
    users.append({"id": index + 1, "uuid": value, "speed_limit": 0, "device_limit": 0})
node = {
    "id": 10,
    "listen_ip": "127.0.0.1",
    "server_port": 28711,
    "network": "xhttp",
    "network_settings": {
        "path": "/xhttp",
        "headers": {"Host": "rust.example"},
        "bridge": {"port": 28710, "fallback": True},
    },
    "protocol": "vless",
    "tls": 0,
    "tls_settings": None,
    "flow": "",
    "encryption": None,
    "encryption_settings": None,
    "trusted_x_forwarded_for": [],
    "base_config": {"push_interval": 2, "pull_interval": 2, "node_report_min_traffic": 0, "device_online_min_traffic": 0},
    "routes": [],
}
with open(state_path, "w", encoding="utf-8") as handle:
    json.dump({"etag": "1", "node": node, "users": {"users": users}, "alive": {"alive": {}}}, handle, separators=(",", ":"))
with open(uuid_path, "w", encoding="utf-8") as handle:
    handle.write("\n".join(uuids) + "\n")
PY

  local first_uuid last_uuid
  first_uuid=$(sed -n '1p' "$dir/uuids.txt")
  last_uuid=$(sed -n '$p' "$dir/uuids.txt")

  cat > "$dir/config.json" <<EOF
{
  "Log": {"Level": "info", "Output": "$dir/node.log", "Access": "none", "Ansi": false},
  "Nodes": [{"ApiHost": "http://127.0.0.1:$PANEL_PORT", "NodeID": 10, "ApiKey": "test", "Timeout": 30, "RetryCount": 1}],
  "PprofPort": 0,
  "Runtime": {
    "ConfigWatchIntervalSecs": 1,
    "PanelConnectTimeoutSecs": 5,
    "PanelRequestTimeoutSecs": 30,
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
    "AccountDir": "$dir/acme",
    "Http01Bind": "127.0.0.1:0",
    "RenewCheckIntervalSecs": 86400
  }
}
EOF

  cat > "$dir/xray-server.json" <<EOF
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
      "security": "none",
      "sockopt": {"trustedXForwardedFor": ["$MARKER"]},
      "xhttpSettings": {"path": "/xhttp", "mode": "stream-up"}
    }
  }],
  "outbounds": [{"protocol": "freedom"}]
}
EOF

  write_client "$dir/client-first.json" "$SOCKS_FIRST" "$first_uuid"
  write_client "$dir/client-last.json" "$SOCKS_LAST" "$last_uuid"

  "$XRAY" run -test -c "$dir/xray-server.json" >/dev/null || fail "level $level: xray server invalid"
  "$XRAY" run -test -c "$dir/client-first.json" >/dev/null || fail "level $level: first client invalid"
  "$XRAY" run -test -c "$dir/client-last.json" >/dev/null || fail "level $level: last client invalid"

  python3 "$MOCK" --state "$dir/state.json" --port "$PANEL_PORT" --dir "$dir" > "$dir/mock.out" 2>&1 &
  pids+=($!)
  for _ in $(seq 1 100); do
    curl -s --max-time 1 "http://127.0.0.1:$PANEL_PORT/api/v2/server/config" >/dev/null 2>&1 && break
    sleep 0.1
  done

  python3 "$HTTP" "$HTTP_PORT" > "$dir/http.out" 2>&1 &
  pids+=($!)

  local start_ms end_ms
  start_ms=$(date +%s%3N)
  "$NODE" --config "$dir/config.json" > "$dir/node.out" 2>&1 &
  local node_pid=$!
  pids+=($node_pid)
  for _ in $(seq 1 600); do
    grep -q "node runtime started.*users=$level" "$dir/node.log" 2>/dev/null && break
    sleep 0.1
  done
  grep -q "node runtime started.*users=$level" "$dir/node.log" || fail "level $level: runtime did not start with $level users"
  grep -q "XHTTP bridge listener started" "$dir/node.log" || fail "level $level: bridge did not start"
  end_ms=$(date +%s%3N)
  local startup_ms=$((end_ms - start_ms))

  "$XRAY" run -c "$dir/xray-server.json" > "$dir/xray-server.out" 2>&1 &
  pids+=($!)
  for _ in $(seq 1 100); do
    python3 -c "import socket; socket.create_connection(('127.0.0.1', $XHTTP_PORT), 0.2).close()" 2>/dev/null && break
    sleep 0.1
  done
  python3 -c "import socket; socket.create_connection(('127.0.0.1', $XHTTP_PORT), 0.2).close()" 2>/dev/null \
    || fail "level $level: xray did not start"

  python3 -c "open('$dir/expect','wb').write(b'x'*200000+b'END')"
  for name in first last; do
    local socks uuid_value
    if [ "$name" = first ]; then socks=$SOCKS_FIRST; uuid_value=$first_uuid; else socks=$SOCKS_LAST; uuid_value=$last_uuid; fi
    "$XRAY" run -c "$dir/client-$name.json" > "$dir/client-$name.out" 2>&1 &
    pids+=($!)
    for _ in $(seq 1 100); do
      python3 -c "import socket; socket.create_connection(('127.0.0.1', $socks), 0.2).close()" 2>/dev/null && break
      sleep 0.1
    done
    python3 -c "import socket; socket.create_connection(('127.0.0.1', $socks), 0.2).close()" 2>/dev/null \
      || fail "level $level: $name socks did not start"
    curl -s --max-time 30 --socks5-hostname "127.0.0.1:$socks" "http://127.0.0.1:$HTTP_PORT/" -o "$dir/get-$name.bin" \
      || fail "level $level: $name user request failed"
    cmp -s "$dir/expect" "$dir/get-$name.bin" || fail "level $level: $name user body mismatch"
  done

  local rust_rss xray_rss rust_fd xray_fd
  rust_rss=$(ps -o rss= -p "$node_pid" | tr -d ' ')
  rust_fd=$(find "/proc/$node_pid/fd" -maxdepth 1 -type l 2>/dev/null | wc -l)
  local xray_pid
  xray_pid=$(pgrep -f "$dir/xray-server.json" | head -n 1)
  xray_rss=$(ps -o rss= -p "$xray_pid" | tr -d ' ')
  xray_fd=$(find "/proc/$xray_pid/fd" -maxdepth 1 -type l 2>/dev/null | wc -l)
  echo "XHTTP_FALLBACK_SCALE level=$level startup_ms=$startup_ms rust_rss=${rust_rss}KB xray_rss=${xray_rss}KB rust_fd=$rust_fd xray_fd=$xray_fd"

  for pid in "${pids[@]:-}"; do kill "$pid" 2>/dev/null || true; done
  for pid in "${pids[@]:-}"; do wait "$pid" 2>/dev/null || true; done
  pids=()
  sleep 0.5
}

for level in $LEVELS; do
  run_level "$level"
done

echo "XHTTP_FALLBACK_SCALE_PASS levels=$LEVELS"
