#!/bin/bash
# Scale the Rust -> Xray user sync and verify the first/last user still route.
set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
BIN=${BIN:-/opt/build-target/debug}
XRAY=${XRAY:-/opt/xray-test/xray}
NODE=$BIN/v2node-rust
MOCK=$SCRIPT_DIR/mock_panel.py
HTTP=$SCRIPT_DIR/http_echo.py
LEVELS=${LEVELS:-"100 1000 5000"}
RESTART=${RESTART:-0}
RUST_RESTART=${RUST_RESTART:-0}
BATCH=${BATCH:-0}
BRIDGE_PORT=23110
XHTTP_PORT=23111
API_PORT=23100
HTTP_PORT=23114
SOCKS_FIRST=23115
SOCKS_LAST=23116
PANEL_PORT=28192
HOST=rust.example

run_level() {
  local n=$1
  local dir
  dir=$(mktemp -d /tmp/v2node-xhttp-scale.XXXXXX)
  local -a pids=()
  local node_pid="" xray_pid=""

  cleanup() {
    for pid in "${pids[@]:-}"; do
      kill "$pid" 2>/dev/null || true
    done
    for pid in "${pids[@]:-}"; do
      wait "$pid" 2>/dev/null || true
    done
  }
  fail() {
    echo "XHTTP_SCALE_FAIL n=$n: $*"
    for log in "$dir"/*.log "$dir"/*.out; do
      [ -f "$log" ] || continue
      echo "--- $log ---"
      tail -n 60 "$log"
    done
    cleanup
    exit 1
  }

  python3 - "$dir/state.json" "$n" <<'PY'
import json
import sys
import uuid

path, count = sys.argv[1], int(sys.argv[2])
users = [
    {
        "id": i,
        "uuid": str(uuid.UUID(int=i)),
        "speed_limit": 0,
        "device_limit": 0,
    }
    for i in range(1, count + 1)
]
state = {
    "etag": "1",
    "node": {
        "id": 10,
        "listen_ip": "127.0.0.1",
        "server_port": 23110,
        "network": "xhttp",
        "network_settings": {
            "path": "/xhttp",
            "headers": {"Host": "rust.example"},
            "bridge": {"port": 23110},
            "xray": {"api_endpoint": "http://127.0.0.1:23100", "inbound_tag": "xhttp-in"},
        },
        "protocol": "vless",
        "tls": 0,
        "tls_settings": None,
        "flow": "",
        "encryption": "none",
        "encryption_settings": None,
        "trusted_x_forwarded_for": [],
        "base_config": {
            "push_interval": 2,
            "pull_interval": 2,
            "node_report_min_traffic": 0,
            "device_online_min_traffic": 0,
        },
        "routes": [],
    },
    "users": {"users": users},
    "alive": {"alive": {}},
}
json.dump(state, open(path, "w", encoding="utf-8"))
PY

  cat > "$dir/config.json" <<EOF
{
  "Log": {"Level": "info", "Output": "$dir/node.log", "Access": "none", "Ansi": false},
  "Nodes": [{"ApiHost": "http://127.0.0.1:$PANEL_PORT", "NodeID": 10, "ApiKey": "test", "Timeout": 10, "RetryCount": 1}],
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
  "api": {"tag": "api", "services": ["HandlerService", "RoutingService"]},
  "inbounds": [
    {"tag": "api", "listen": "127.0.0.1", "port": $API_PORT, "protocol": "tunnel", "settings": {"rewriteAddress": "127.0.0.1"}},
    {
      "tag": "xhttp-in",
      "listen": "127.0.0.1",
      "port": $XHTTP_PORT,
      "protocol": "vless",
      "settings": {"clients": [], "decryption": "none"},
      "streamSettings": {"network": "xhttp", "security": "none", "xhttpSettings": {"path": "/xhttp", "mode": "packet-up"}}
    }
  ],
  "outbounds": [{"tag": "direct", "protocol": "freedom"}],
  "routing": {"rules": [{"type": "field", "inboundTag": ["api"], "outboundTag": "api"}]}
}
EOF

  "$XRAY" run -test -c "$dir/xray-server.json" >/dev/null || fail "xray config invalid"

  python3 "$MOCK" --state "$dir/state.json" --port "$PANEL_PORT" --dir "$dir" > "$dir/mock.out" 2>&1 &
  pids+=($!)
  for _ in $(seq 1 50); do
    curl -s --max-time 1 "http://127.0.0.1:$PANEL_PORT/api/v2/server/config" >/dev/null 2>&1 && break
    sleep 0.1
  done
  curl -s --max-time 1 "http://127.0.0.1:$PANEL_PORT/api/v2/server/config" >/dev/null 2>&1 || fail "mock panel did not start"

  python3 "$HTTP" "$HTTP_PORT" > "$dir/http.out" 2>&1 &
  pids+=($!)

  "$XRAY" run -c "$dir/xray-server.json" > "$dir/xray.out" 2>&1 &
  xray_pid=$!
  pids+=($xray_pid)
  for _ in $(seq 1 100); do
    python3 -c "import socket; socket.create_connection(('127.0.0.1', $API_PORT), 0.2).close()" 2>/dev/null \
      && python3 -c "import socket; socket.create_connection(('127.0.0.1', $XHTTP_PORT), 0.2).close()" 2>/dev/null \
      && break
    sleep 0.1
  done
  python3 -c "import socket; socket.create_connection(('127.0.0.1', $API_PORT), 0.2).close()" 2>/dev/null || fail "xray api did not start"
  python3 -c "import socket; socket.create_connection(('127.0.0.1', $XHTTP_PORT), 0.2).close()" 2>/dev/null || fail "xray xhttp did not start"

  local started ended
  started=$(date +%s%N)
  "$NODE" --config "$dir/config.json" > "$dir/node.out" 2>&1 &
  node_pid=$!
  pids+=($node_pid)
  for _ in $(seq 1 1800); do
    grep -q "node runtime started" "$dir/node.log" 2>/dev/null && break
    if ! kill -0 "$node_pid" 2>/dev/null; then
      fail "node exited before sync completed"
    fi
    sleep 0.5
  done
  grep -q "node runtime started" "$dir/node.log" 2>/dev/null || fail "node sync did not complete"
  ended=$(date +%s%N)
  local startup_ms=$(( (ended - started) / 1000000 ))

  local node_rss xray_rss node_fd xray_fd
  node_rss=$(awk '/VmRSS/{print $2}' "/proc/$node_pid/status")
  xray_rss=$(awk '/VmRSS/{print $2}' "/proc/$xray_pid/status")
  node_fd=$(ls "/proc/$node_pid/fd" | wc -l)
  xray_fd=$(ls "/proc/$xray_pid/fd" | wc -l)

  local first_uuid last_uuid
  first_uuid=$(python3 -c 'import uuid; print(uuid.UUID(int=1))')
  last_uuid=$(python3 -c "import uuid; print(uuid.UUID(int=$n))")
  for spec in "first $SOCKS_FIRST $first_uuid" "last $SOCKS_LAST $last_uuid"; do
    set -- $spec
    local name=$1 socks=$2 uuid=$3
    cat > "$dir/xray-client-$name.json" <<EOF
{
  "log": {"loglevel": "warning"},
  "inbounds": [{"tag": "socks", "listen": "127.0.0.1", "port": $socks, "protocol": "socks", "settings": {"udp": false}}],
  "outbounds": [{
    "tag": "xhttp-out",
    "protocol": "vless",
    "mux": {"enabled": false},
    "settings": {"vnext": [{"address": "127.0.0.1", "port": $XHTTP_PORT, "users": [{"id": "$uuid", "encryption": "none", "level": 0}]}]},
    "streamSettings": {"network": "xhttp", "security": "none", "xhttpSettings": {"path": "/xhttp", "mode": "packet-up"}}
  }]
}
EOF
    "$XRAY" run -test -c "$dir/xray-client-$name.json" >/dev/null || fail "client $name config invalid"
    "$XRAY" run -c "$dir/xray-client-$name.json" > "$dir/xray-client-$name.out" 2>&1 &
    pids+=($!)
    for _ in $(seq 1 100); do
      python3 -c "import socket; socket.create_connection(('127.0.0.1', $socks), 0.2).close()" 2>/dev/null && break
      sleep 0.1
    done
    python3 -c "import socket; socket.create_connection(('127.0.0.1', $socks), 0.2).close()" 2>/dev/null || fail "client $name socks did not start"
    curl -s --max-time 30 --socks5-hostname "127.0.0.1:$socks" "http://example.com/" -o "$dir/get-$name.html" \
      || fail "traffic failed for $name"
    grep -q "Example Domain" "$dir/get-$name.html" || fail "traffic body mismatch for $name"
  done

  local rebuild_ms=""
  if [ "$RESTART" = 1 ]; then
    local restart_started
    restart_started=$(date +%s%N)
    kill "$xray_pid"
    wait "$xray_pid" 2>/dev/null || true
    "$XRAY" run -c "$dir/xray-server.json" > "$dir/xray-restart.out" 2>&1 &
    xray_pid=$!
    pids+=($xray_pid)
    for _ in $(seq 1 100); do
      python3 -c "import socket; socket.create_connection(('127.0.0.1', $API_PORT), 0.2).close()" 2>/dev/null \
        && python3 -c "import socket; socket.create_connection(('127.0.0.1', $XHTTP_PORT), 0.2).close()" 2>/dev/null \
        && break
      sleep 0.1
    done
    for _ in $(seq 1 1800); do
      grep -q "xray inbound user set differs; rebuilding" "$dir/node.log" && break
      kill -0 "$node_pid" 2>/dev/null || fail "node exited during rebuild"
      sleep 0.5
    done
    grep -q "xray inbound user set differs; rebuilding" "$dir/node.log" || fail "rebuild was not detected"
    local ok=1
    for _ in $(seq 1 900); do
      ok=1
      for spec in "first $SOCKS_FIRST" "last $SOCKS_LAST"; do
        set -- $spec
        local name=$1 socks=$2
        if ! curl -s --max-time 10 --socks5-hostname "127.0.0.1:$socks" "http://example.com/" -o "$dir/rebuild-$name.html"; then
          ok=0
          break
        fi
        grep -q "Example Domain" "$dir/rebuild-$name.html" || ok=0
      done
      [ "$ok" = 1 ] && break
      sleep 1
    done
    [ "$ok" = 1 ] || fail "traffic did not recover after Xray restart"
    local restart_ended
    restart_ended=$(date +%s%N)
    rebuild_ms=$(( (restart_ended - restart_started) / 1000000 ))
  fi

  local rust_restart_ms=""
  if [ "$RUST_RESTART" = 1 ]; then
    local rust_started
    rust_started=$(date +%s%N)
    kill -9 "$node_pid" 2>/dev/null || true
    wait "$node_pid" 2>/dev/null || true
    "$NODE" --config "$dir/config.json" > "$dir/node-restart.out" 2>&1 &
    node_pid=$!
    pids+=($node_pid)
    local starts
    starts=$(grep -c "node runtime started" "$dir/node.log" 2>/dev/null || true)
    for _ in $(seq 1 1800); do
      local now
      now=$(grep -c "node runtime started" "$dir/node.log" 2>/dev/null || true)
      [ "$now" -gt "$starts" ] && break
      kill -0 "$node_pid" 2>/dev/null || fail "node exited during Rust restart"
      sleep 0.5
    done
    [ "$(grep -c "node runtime started" "$dir/node.log" 2>/dev/null || true)" -gt "$starts" ] \
      || fail "Rust restart sync did not complete"
    local ok=1
    for _ in $(seq 1 300); do
      ok=1
      for spec in "first $SOCKS_FIRST" "last $SOCKS_LAST"; do
        set -- $spec
        local name=$1 socks=$2
        if ! curl -s --max-time 10 --socks5-hostname "127.0.0.1:$socks" "http://example.com/" -o "$dir/rust-restart-$name.html"; then
          ok=0
          break
        fi
        grep -q "Example Domain" "$dir/rust-restart-$name.html" || ok=0
      done
      [ "$ok" = 1 ] && break
      sleep 1
    done
    [ "$ok" = 1 ] || fail "traffic did not recover after Rust restart"
    local rust_ended
    rust_ended=$(date +%s%N)
    rust_restart_ms=$(( (rust_ended - rust_started) / 1000000 ))
  fi

  local batch_ms=""
  if [ "$BATCH" = 1 ]; then
    local batch_started
    batch_started=$(date +%s%N)
    python3 - "$dir/state.json" "$n" <<'PY'
import json
import sys

path, count = sys.argv[1], int(sys.argv[2])
state = json.load(open(path, encoding="utf-8"))
keep = max(1, count // 2)
state["users"]["users"] = [u for u in state["users"]["users"] if u["id"] <= keep]
state["etag"] = str(int(state.get("etag", "1")) + 1)
json.dump(state, open(path, "w", encoding="utf-8"))
PY
    for _ in $(seq 1 1800); do
      if curl -s --max-time 10 --socks5-hostname "127.0.0.1:$SOCKS_FIRST" "http://example.com/" -o "$dir/batch-first.html" \
        && grep -q "Example Domain" "$dir/batch-first.html" \
        && ! curl -s --max-time 10 --socks5-hostname "127.0.0.1:$SOCKS_LAST" "http://example.com/" -o /dev/null; then
        break
      fi
      sleep 0.5
    done
    local last_ok=1
    curl -s --max-time 10 --socks5-hostname "127.0.0.1:$SOCKS_LAST" "http://example.com/" -o /dev/null && last_ok=0 || true
    [ "$last_ok" = 1 ] || fail "last user still works after batch disable"
    local batch_ended
    batch_ended=$(date +%s%N)
    batch_ms=$(( (batch_ended - batch_started) / 1000000 ))
  fi

  echo "XHTTP_SCALE_OK n=$n startup_ms=$startup_ms rebuild_ms=${rebuild_ms:-0} rust_restart_ms=${rust_restart_ms:-0} batch_ms=${batch_ms:-0} node_rss_kb=$node_rss xray_rss_kb=$xray_rss node_fd=$node_fd xray_fd=$xray_fd"
  cleanup
  rm -rf "$dir"
}

for n in $LEVELS; do
  run_level "$n"
  sleep 1
done
echo "XHTTP_SCALE_PASS levels=$LEVELS restart=$RESTART rust_restart=$RUST_RESTART batch=$BATCH"
