#!/bin/bash
# Local loopback test for the XHTTP metadata gateway (no Cloudflare).
set -euo pipefail

DIR=$(mktemp -d /tmp/v2node-xhttp-gateway.XXXXXX)
SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
BIN=${BIN:-/opt/build-target/debug}
XRAY=${XRAY:-/opt/xray-test/xray}
NODE=$BIN/v2node-rust
GATEWAY=$BIN/xhttp_gateway
MOCK=$SCRIPT_DIR/mock_panel.py
HTTP=$SCRIPT_DIR/http_echo.py
UUID=$(python3 -c 'import uuid; print(uuid.uuid4())')
BRIDGE_PORT=29610
XHTTP_PORT=29611
GATEWAY_PORT=29612
SOCKS=29616
HTTP_PORT=29615
PANEL=29690
HOST=rust.example
REAL_IP=203.0.113.10
SPOOF_IP=198.51.100.9
MARKER=X-Wxmuma-Edge-Trusted

pids=()
cleanup() {
  for pid in "${pids[@]:-}"; do kill "$pid" 2>/dev/null || true; done
  for pid in "${pids[@]:-}"; do wait "$pid" 2>/dev/null || true; done
  rm -rf "$DIR"
}
trap cleanup EXIT

fail() {
  echo "XHTTP_GATEWAY_FAIL: $*"
  for log in "$DIR"/*.log "$DIR"/*.out; do
    [ -f "$log" ] || continue
    echo "--- $log ---"
    tail -n 80 "$log"
  done
  exit 1
}

openssl req -x509 -newkey rsa:2048 -nodes -keyout "$DIR/key.pem" -out "$DIR/cert.pem" \
  -days 1 -subj "/CN=$HOST" >/dev/null 2>&1 || fail "openssl failed"
cert_sha=$(openssl x509 -in "$DIR/cert.pem" -outform der | sha256sum | awk '{print $1}')

cat > "$DIR/state.json" <<EOF
{"etag":"1","node":{"id":10,"listen_ip":"127.0.0.1","server_port":$XHTTP_PORT,"network":"xhttp","network_settings":{"path":"/xhttp","headers":{"Host":"$HOST"},"bridge":{"port":$BRIDGE_PORT,"fallback":true}},"protocol":"vless","tls":0,"tls_settings":null,"flow":"","trusted_x_forwarded_for":[],"base_config":{"push_interval":2,"pull_interval":2,"node_report_min_traffic":0,"device_online_min_traffic":0},"routes":[]},"users":{"users":[{"id":1,"uuid":"$UUID","speed_limit":0,"device_limit":0}]},"alive":{"alive":{}}}
EOF
cat > "$DIR/node.json" <<EOF
{"Log":{"Level":"info","Output":"$DIR/node.log","Access":"none","Ansi":false},"Nodes":[{"ApiHost":"http://127.0.0.1:$PANEL","NodeID":10,"ApiKey":"test","Timeout":5,"RetryCount":1}],"PprofPort":0,"Runtime":{"ConfigWatchIntervalSecs":1,"PanelConnectTimeoutSecs":3,"PanelRequestTimeoutSecs":5,"PanelRetryCount":1,"PanelRetryBackoffMs":100,"DefaultPullIntervalSecs":2,"DefaultPushIntervalSecs":2,"WsHandshakeTimeoutSecs":4,"WsMaxHeaderBytes":8192,"WsEarlyDataMaxBytes":2048,"ConnectionIdleTimeoutSecs":120,"DrainTimeoutSecs":5,"TcpConnectTimeoutSecs":5,"UdpIdleTimeoutSecs":5,"RelayBufferSize":32768,"AllowPrivateTargets":true,"TlsHandshakeTimeoutSecs":4,"TlsMinVersion":"1.2","TlsMaxVersion":"1.3","TlsAlpn":["http/1.1"],"CertReloadIntervalSecs":5},"Acme":{"DirectoryUrl":"https://acme-staging-v02.api.letsencrypt.org/directory","Email":"","AccountDir":"$DIR/acme","Http01Bind":"127.0.0.1:0","RenewCheckIntervalSecs":86400}}
EOF
cat > "$DIR/xray-server.json" <<EOF
{"log":{"loglevel":"warning"},"inbounds":[{"tag":"xhttp-in","listen":"127.0.0.1","port":$XHTTP_PORT,"protocol":"vless","settings":{"clients":[],"decryption":"none","fallbacks":[{"dest":"127.0.0.1:$BRIDGE_PORT","xver":2}]},"streamSettings":{"network":"xhttp","security":"none","sockopt":{"trustedXForwardedFor":["$MARKER"]},"xhttpSettings":{"path":"/xhttp","mode":"stream-up"}}}],"outbounds":[{"protocol":"freedom"}]}
EOF
cat > "$DIR/xray-client.json" <<EOF
{"log":{"loglevel":"debug"},"inbounds":[{"listen":"127.0.0.1","port":$SOCKS,"protocol":"socks","settings":{"udp":false}}],"outbounds":[{"protocol":"vless","settings":{"vnext":[{"address":"127.0.0.1","port":$GATEWAY_PORT,"users":[{"id":"$UUID","encryption":"none"}]}]},"streamSettings":{"network":"xhttp","security":"tls","tlsSettings":{"serverName":"$HOST","pinnedPeerCertSha256":"$cert_sha","alpn":["h2"]},"xhttpSettings":{"host":"$HOST","path":"/xhttp","mode":"stream-up","headers":{"CF-Connecting-IP":"$REAL_IP","X-Forwarded-For":"$SPOOF_IP"}}}}]}
EOF

"$XRAY" run -test -c "$DIR/xray-server.json" >/dev/null || fail "xray server invalid"
"$XRAY" run -test -c "$DIR/xray-client.json" >/dev/null || fail "xray client invalid"
python3 "$MOCK" --state "$DIR/state.json" --port "$PANEL" --dir "$DIR" > "$DIR/mock.out" 2>&1 & pids+=($!)
for _ in $(seq 1 50); do
  curl -s --max-time 1 "http://127.0.0.1:$PANEL/api/v2/server/config" >/dev/null 2>&1 && break
  sleep 0.1
done
python3 "$HTTP" "$HTTP_PORT" > "$DIR/http.out" 2>&1 & pids+=($!)
"$NODE" --config "$DIR/node.json" > "$DIR/node.out" 2>&1 & pids+=($!)
for _ in $(seq 1 60); do
  grep -q "XHTTP bridge listener started" "$DIR/node.log" 2>/dev/null && break
  sleep 0.2
done
grep -q "XHTTP bridge listener started" "$DIR/node.log" || fail "rust bridge did not start"
"$XRAY" run -c "$DIR/xray-server.json" > "$DIR/xray-server.out" 2>&1 & pids+=($!)
for _ in $(seq 1 60); do
  python3 -c "import socket; socket.create_connection(('127.0.0.1',$XHTTP_PORT),0.2).close()" 2>/dev/null && break
  sleep 0.1
done
"$GATEWAY" --listen "127.0.0.1:$GATEWAY_PORT" --upstream "127.0.0.1:$XHTTP_PORT" \
  --cert "$DIR/cert.pem" --key "$DIR/key.pem" --marker "$MARKER" > "$DIR/gateway.out" 2>&1 & pids+=($!)
for _ in $(seq 1 60); do
  python3 -c "import socket; socket.create_connection(('127.0.0.1',$GATEWAY_PORT),0.2).close()" 2>/dev/null && break
  sleep 0.1
done
"$XRAY" run -c "$DIR/xray-client.json" > "$DIR/xray-client.out" 2>&1 & pids+=($!)
for _ in $(seq 1 60); do
  python3 -c "import socket; socket.create_connection(('127.0.0.1',$SOCKS),0.2).close()" 2>/dev/null && break
  sleep 0.1
done
python3 -c "import socket; socket.create_connection(('127.0.0.1',$SOCKS),0.2).close()" 2>/dev/null || fail "xray client did not start"

python3 -c "open('$DIR/expect','wb').write(b'x'*200000+b'END')"
curl -sS --max-time 30 --socks5-hostname "127.0.0.1:$SOCKS" "http://127.0.0.1:$HTTP_PORT/" -o "$DIR/get.bin" \
  || fail "GET through gateway failed"
cmp -s "$DIR/expect" "$DIR/get.bin" || fail "GET body mismatch"
sleep 4
python3 - "$DIR/reports.log" "$REAL_IP" "$SPOOF_IP" <<'PY'
import json, sys
path, real, spoof = sys.argv[1], sys.argv[2], sys.argv[3]
ips=set()
for line in open(path, encoding="utf-8"):
    if not line.startswith("/api/v1/server/UniProxy/alive "): continue
    for values in json.loads(line.split(" ",1)[1]).values(): ips.update(values)
assert "127.0.0.1" not in ips, ips
assert real in ips, ips
assert spoof not in ips, ips
print("XHTTP_GATEWAY_REAL_IP_OK")
PY
grep -Fqi "$MARKER" "$DIR/gateway.out" 2>/dev/null && fail "gateway logged the marker header"
grep -Fq "$SPOOF_IP" "$DIR/gateway.out" 2>/dev/null && fail "gateway logged a spoofed XFF value"
grep -q "gateway TLS handshake failed" "$DIR/gateway.out" 2>/dev/null && fail "gateway logged a readiness-probe TLS failure"
echo "XHTTP_GATEWAY_PASS dir=$DIR"
