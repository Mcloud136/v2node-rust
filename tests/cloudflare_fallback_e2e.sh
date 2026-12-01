#!/bin/bash
# Real Cloudflare fallback baseline test: temporary tunnel/DNS + TLS/H2 + stream-up.
set -euo pipefail

DIR=$(mktemp -d /tmp/wxmuma-cf-fallback.XXXXXX)
SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
BIN=${BIN:-/tmp/xhttp-fb-test}
XRAY=${XRAY:-$BIN/xray}
NODE=$BIN/v2node-rust
GEN=$BIN/gen_x25519
MOCK=$SCRIPT_DIR/mock_panel.py
HTTP=$SCRIPT_DIR/http_echo.py
CF_HOST=${CF_HOST:?CF_HOST is required}
CF_MARKER=${CF_MARKER:?CF_MARKER is required}
CF_TUNNEL=${CF_TUNNEL:-wxmuma-xhttp-fb-$(date +%s)}
CF_TOKEN_FILE=${CF_TOKEN_FILE:-/tmp/cf-token-test}
CF_DNS_TOKEN_FILE=${CF_DNS_TOKEN_FILE:-$CF_TOKEN_FILE}
CF_RULE_TOKEN_FILE=${CF_RULE_TOKEN_FILE:-$CF_TOKEN_FILE}
CF_ZONE_FILE=${CF_ZONE_FILE:-/tmp/cf-zone-test}
CF_EDGE_IP=${CF_EDGE_IP:-}
SPOOF_XFF=${SPOOF_XFF:-}
SKIP_DNS_WAIT=${SKIP_DNS_WAIT:-0}
APPLY_RULE=${APPLY_RULE:-0}
SOAK_MB=${SOAK_MB:-0}
IDLE_SECS=${IDLE_SECS:-0}
CLIENT=${CLIENT:-xray}
MIHOMO_WAIT=${MIHOMO_WAIT:-180}
USE_GATEWAY=${USE_GATEWAY:-0}
GATEWAY_PORT=${GATEWAY_PORT:-29512}
GATEWAY_BIN=${GATEWAY_BIN:-$BIN/xhttp_gateway}
GATEWAY_MARKER=${GATEWAY_MARKER:-X-Wxmuma-Edge-Trusted}
EXPECT_IP=${EXPECT_IP:-}
CF_ZONE_NAME=${CF_ZONE_NAME:-}
CF_RULE_TOOL=${CF_RULE_TOOL:-$SCRIPT_DIR/../script/cloudflare_transform_rule.py}
EXPECT=${EXPECT:-real}
BRIDGE=29510
XHTTP=29511
SOCKS=29516
HTTP_PORT=29515
HOLD_PORT=29517
PANEL=29590
METRICS=29591

pids=()
cf_pid=""
tunnel_created=0
tunnel_stopped=0
rule_applied=0
cleanup() {
  local status=$?
  set +e
  for pid in "${pids[@]:-}"; do
    kill "$pid" 2>/dev/null
  done
  for pid in "${pids[@]:-}"; do
    wait "$pid" 2>/dev/null
  done
  if [ "$rule_applied" = 1 ] && [ -f "$CF_RULE_TOOL" ] && [ -f "$CF_RULE_TOKEN_FILE" ]; then
    CLOUDFLARE_API_TOKEN=$(cat "$CF_RULE_TOKEN_FILE") \
      CF_ZONE_NAME="$CF_ZONE_NAME" CF_TEST_HOST="$CF_HOST" CF_TEST_PATH="/xhttp" \
      CF_MARKER="$CF_MARKER" CF_RULE_STATE="$DIR/cf-rule-state.json" \
      python3 "$CF_RULE_TOOL" cleanup >/dev/null 2>&1
  fi
  if [ "$tunnel_created" = 1 ] && [ "$tunnel_stopped" = 0 ]; then
    cloudflared tunnel delete -f "$CF_TUNNEL" >/dev/null 2>&1
  fi
  if [ -f "$CF_DNS_TOKEN_FILE" ] && [ -f "$CF_ZONE_FILE" ]; then
    TOKEN=$(cat "$CF_DNS_TOKEN_FILE")
    ZONE=$(cat "$CF_ZONE_FILE")
    response=$(curl -sS --max-time 15 -H "Authorization: Bearer $TOKEN" \
      "https://api.cloudflare.com/client/v4/zones/$ZONE/dns_records?name=$CF_HOST" 2>/dev/null || true)
    ids=$(printf '%s' "$response" | python3 -c 'import json,sys
try:
    data=json.load(sys.stdin)
    for item in (data.get("result") or []):
        print(item.get("id",""))
except Exception:
    pass' 2>/dev/null)
    for id in $ids; do
      [ -n "$id" ] || continue
      curl -sS --max-time 15 -X DELETE -H "Authorization: Bearer $TOKEN" \
        "https://api.cloudflare.com/client/v4/zones/$ZONE/dns_records/$id" >/dev/null 2>&1 || true
    done
  fi
  rm -rf "$DIR"
  exit "$status"
}
trap cleanup EXIT

fail() {
  echo "CF_FALLBACK_E2E_FAIL: $*"
  for log in "$DIR"/*.log "$DIR"/*.out; do
    [ -f "$log" ] || continue
    echo "--- $log ---"
    tail -n 80 "$log"
  done
  exit 1
}

[ -f "$CF_DNS_TOKEN_FILE" ] || fail "CF DNS token file missing: $CF_DNS_TOKEN_FILE"
if [ "$APPLY_RULE" = 1 ]; then
  [ -f "$CF_RULE_TOKEN_FILE" ] || fail "CF rule token file missing: $CF_RULE_TOKEN_FILE"
fi
[ -f "$CF_ZONE_FILE" ] || fail "CF zone file missing: $CF_ZONE_FILE"
[ -f /root/.cloudflared/cert.pem ] || fail "cloudflared cert missing"
command -v cloudflared >/dev/null || fail "cloudflared missing"

keys=$("$GEN")
rust_private=$(printf '%s\n' "$keys" | sed -n 's/^PRIVATE=//p')
rust_public=$(printf '%s\n' "$keys" | sed -n 's/^PUBLIC=//p')
[ -n "$rust_private" ] && [ -n "$rust_public" ] || fail "gen_x25519 failed"
client_encryption="mlkem768x25519plus.native.1rtt.$rust_public"
UUID=$(python3 -c 'import uuid; print(uuid.uuid4())')

openssl req -x509 -newkey rsa:2048 -nodes -keyout "$DIR/key.pem" -out "$DIR/cert.pem" \
  -days 1 -subj "/CN=$CF_HOST" >/dev/null 2>&1 || fail "openssl failed"

cat > "$DIR/state.json" <<EOF
{"etag":"1","node":{"id":10,"listen_ip":"127.0.0.1","server_port":$XHTTP,"network":"xhttp","network_settings":{"path":"/xhttp","headers":{"Host":"$CF_HOST"},"bridge":{"port":$BRIDGE,"fallback":true}},"protocol":"vless","tls":0,"tls_settings":null,"flow":"","encryption":"mlkem768x25519plus","encryption_settings":{"mode":"native","rtt":"1rtt","ticket":"0s","server_padding":"","client_padding":"","private_key":"$rust_private","password":"$rust_public"},"trusted_x_forwarded_for":[],"base_config":{"push_interval":2,"pull_interval":2,"node_report_min_traffic":0,"device_online_min_traffic":0},"routes":[]},"users":{"users":[{"id":1,"uuid":"$UUID","speed_limit":0,"device_limit":0}]},"alive":{"alive":{}}}
EOF
cat > "$DIR/node.json" <<EOF
{"Log":{"Level":"info","Output":"$DIR/node.log","Access":"none","Ansi":false},"Nodes":[{"ApiHost":"http://127.0.0.1:$PANEL","NodeID":10,"ApiKey":"test","Timeout":30,"RetryCount":1}],"PprofPort":0,"Runtime":{"ConfigWatchIntervalSecs":1,"PanelConnectTimeoutSecs":5,"PanelRequestTimeoutSecs":30,"PanelRetryCount":1,"PanelRetryBackoffMs":100,"DefaultPullIntervalSecs":2,"DefaultPushIntervalSecs":2,"WsHandshakeTimeoutSecs":4,"WsMaxHeaderBytes":8192,"WsEarlyDataMaxBytes":2048,"ConnectionIdleTimeoutSecs":1900,"DrainTimeoutSecs":5,"TcpConnectTimeoutSecs":5,"UdpIdleTimeoutSecs":5,"RelayBufferSize":32768,"AllowPrivateTargets":true,"TlsHandshakeTimeoutSecs":4,"TlsMinVersion":"1.2","TlsMaxVersion":"1.3","TlsAlpn":["http/1.1"],"CertReloadIntervalSecs":5},"Acme":{"DirectoryUrl":"https://acme-staging-v02.api.letsencrypt.org/directory","Email":"","AccountDir":"$DIR/acme","Http01Bind":"127.0.0.1:0","RenewCheckIntervalSecs":86400}}
EOF
if [ "$USE_GATEWAY" = 1 ]; then
  [ -x "$GATEWAY_BIN" ] || fail "gateway binary missing: $GATEWAY_BIN"
  server_security='"security":"none",'
  server_marker="$GATEWAY_MARKER"
  origin_service="https://127.0.0.1:$GATEWAY_PORT"
else
  server_security='"security":"tls","tlsSettings":{"certificates":[{"certificateFile":"'"$DIR/cert.pem"'","keyFile":"'"$DIR/key.pem"'"}],"alpn":["h2"]},'
  server_marker="$CF_MARKER"
  origin_service="https://127.0.0.1:$XHTTP"
fi
cat > "$DIR/xray-server.json" <<EOF
{"log":{"loglevel":"warning"},"policy":{"levels":{"0":{"connIdle":1900}}},"inbounds":[{"tag":"xhttp-in","listen":"127.0.0.1","port":$XHTTP,"protocol":"vless","settings":{"clients":[],"decryption":"none","fallbacks":[{"dest":"127.0.0.1:$BRIDGE","xver":2}]},"streamSettings":{"network":"xhttp",$server_security"sockopt":{"trustedXForwardedFor":["$server_marker"]},"xhttpSettings":{"path":"/xhttp","mode":"stream-up"}}}],"outbounds":[{"protocol":"freedom"}]}
EOF
if [ "$USE_GATEWAY" = 1 ]; then
  headers=""
  [ -z "$SPOOF_XFF" ] || headers="\"X-Forwarded-For\": \"$SPOOF_XFF\""
else
  headers="\"$CF_MARKER\": \"1\""
  if [ -n "$SPOOF_XFF" ]; then
    headers="$headers, \"X-Forwarded-For\": \"$SPOOF_XFF\""
  fi
fi
[ -n "$CF_EDGE_IP" ] || CF_EDGE_IP=$(dig @1.1.1.1 +short hk2.wxmuma.cc.cd 2>/dev/null | head -n 1)
[ -n "$CF_EDGE_IP" ] || fail "could not determine Cloudflare edge IP"
cat > "$DIR/xray-client.json" <<EOF
{"log":{"loglevel":"debug"},"policy":{"levels":{"0":{"connIdle":1900}}},"inbounds":[{"listen":"127.0.0.1","port":$SOCKS,"protocol":"socks","settings":{"udp":false}}],"outbounds":[{"protocol":"vless","settings":{"vnext":[{"address":"$CF_EDGE_IP","port":443,"users":[{"id":"$UUID","encryption":"$client_encryption"}]}]},"streamSettings":{"network":"xhttp","security":"tls","tlsSettings":{"serverName":"$CF_HOST","alpn":["h2"]},"xhttpSettings":{"host":"$CF_HOST","path":"/xhttp","mode":"stream-up","headers":{$headers}}}}]}
EOF

"$XRAY" run -test -c "$DIR/xray-server.json" >/dev/null || fail "xray server invalid"
"$XRAY" run -test -c "$DIR/xray-client.json" >/dev/null || fail "xray client invalid"

python3 "$MOCK" --state "$DIR/state.json" --port "$PANEL" --dir "$DIR" > "$DIR/mock.out" 2>&1 & pids+=($!)
for _ in $(seq 1 100); do
  curl -s --max-time 1 "http://127.0.0.1:$PANEL/api/v2/server/config" >/dev/null 2>&1 && break
  sleep 0.1
done
curl -s --max-time 1 "http://127.0.0.1:$PANEL/api/v2/server/config" >/dev/null 2>&1 || fail "mock panel did not start"
python3 "$HTTP" "$HTTP_PORT" > "$DIR/http.out" 2>&1 & pids+=($!)
python3 - "$HOLD_PORT" > "$DIR/hold-server.out" 2>&1 <<'PY' &
import socket, sys, threading

server = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
server.bind(("127.0.0.1", int(sys.argv[1])))
server.listen()

def handle(client):
    try:
        client.recv(4)
        client.sendall(b"pong")
        client.settimeout(3600)
        if client.recv(4):
            client.sendall(b"pong2")
    finally:
        client.close()

while True:
    conn, _ = server.accept()
    threading.Thread(target=handle, args=(conn,), daemon=True).start()
PY
pids+=($!)
"$NODE" --config "$DIR/node.json" > "$DIR/node.out" 2>&1 & pids+=($!)
for _ in $(seq 1 100); do
  grep -q "XHTTP bridge listener started" "$DIR/node.log" 2>/dev/null && break
  sleep 0.1
done
grep -q "XHTTP bridge listener started" "$DIR/node.log" || fail "Rust bridge did not start"
"$XRAY" run -c "$DIR/xray-server.json" > "$DIR/xray-server.out" 2>&1 & pids+=($!)
for _ in $(seq 1 100); do
  python3 -c "import socket; socket.create_connection(('127.0.0.1',$XHTTP),0.2).close()" 2>/dev/null && break
  sleep 0.1
done
python3 -c "import socket; socket.create_connection(('127.0.0.1',$XHTTP),0.2).close()" 2>/dev/null || fail "Xray origin did not start"

if [ "$USE_GATEWAY" = 1 ]; then
  "$GATEWAY_BIN" --listen "127.0.0.1:$GATEWAY_PORT" --upstream "127.0.0.1:$XHTTP" \
    --cert "$DIR/cert.pem" --key "$DIR/key.pem" --marker "$GATEWAY_MARKER" > "$DIR/gateway.out" 2>&1 & pids+=($!)
  for _ in $(seq 1 100); do
    python3 -c "import socket; socket.create_connection(('127.0.0.1',$GATEWAY_PORT),0.2).close()" 2>/dev/null && break
    sleep 0.1
  done
  python3 -c "import socket; socket.create_connection(('127.0.0.1',$GATEWAY_PORT),0.2).close()" 2>/dev/null \
    || fail "gateway did not start"
fi

cloudflared tunnel create --credentials-file "$DIR/creds.json" "$CF_TUNNEL" > "$DIR/tunnel-create.out" 2>&1 \
  || fail "tunnel create failed"
tunnel_created=1
TUNNEL_ID=$(cloudflared tunnel list --output json | python3 -c 'import json,sys
name=sys.argv[1]
for item in json.load(sys.stdin):
    if item.get("name") == name:
        print(item.get("id",""))
        break' "$CF_TUNNEL")
[ -n "$TUNNEL_ID" ] || fail "could not resolve tunnel id"
TOKEN=$(cat "$CF_DNS_TOKEN_FILE")
ZONE=$(cat "$CF_ZONE_FILE")
dns_body=$(python3 -c 'import json,sys
print(json.dumps({"type":"CNAME","name":sys.argv[1],"content":sys.argv[2]+".cfargotunnel.com","proxied":True,"ttl":1}))' "$CF_HOST" "$TUNNEL_ID")
dns_response=$(curl -sS --max-time 15 -X POST -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \
  --data "$dns_body" "https://api.cloudflare.com/client/v4/zones/$ZONE/dns_records") \
  || fail "tunnel DNS API request failed"
printf '%s' "$dns_response" | python3 -c 'import json,sys
d=json.load(sys.stdin)
if not d.get("success"):
    raise SystemExit("DNS create failed: "+json.dumps(d.get("errors")))
print("DNS CNAME created")' || fail "tunnel DNS create failed"
if [ "$SKIP_DNS_WAIT" != 1 ]; then
  for _ in $(seq 1 120); do
    if command -v dig >/dev/null 2>&1; then
      [ -n "$(dig @1.1.1.1 +short "$CF_HOST" 2>/dev/null | head -n 1)" ] && break
    else
      getent hosts "$CF_HOST" >/dev/null 2>&1 && break
    fi
    sleep 1
  done
  if command -v dig >/dev/null 2>&1; then
    [ -n "$(dig @1.1.1.1 +short "$CF_HOST" 2>/dev/null | head -n 1)" ] || fail "test host did not resolve"
  else
    getent hosts "$CF_HOST" >/dev/null 2>&1 || fail "test host did not resolve"
  fi
  sleep 5
fi

cat > "$DIR/cloudflared.yml" <<EOF
tunnel: $TUNNEL_ID
credentials-file: $DIR/creds.json
ingress:
  - hostname: $CF_HOST
    service: $origin_service
    originRequest:
      http2Origin: true
      noTLSVerify: true
      originServerName: $CF_HOST
  - service: http_status:404
EOF
cloudflared tunnel --config "$DIR/cloudflared.yml" --no-autoupdate --loglevel debug --metrics "127.0.0.1:$METRICS" run "$TUNNEL_ID" > "$DIR/cloudflared.out" 2>&1 & cf_pid=$!
pids+=($cf_pid)
for _ in $(seq 1 120); do
  grep -q "Registered tunnel connection" "$DIR/cloudflared.out" 2>/dev/null && break
  sleep 0.5
done
grep -q "Registered tunnel connection" "$DIR/cloudflared.out" || fail "cloudflared did not register"
sleep 8

if [ "$APPLY_RULE" = 1 ]; then
  [ -f "$CF_RULE_TOOL" ] || fail "rule tool missing: $CF_RULE_TOOL"
  [ -n "$CF_ZONE_NAME" ] || fail "CF_ZONE_NAME is required when APPLY_RULE=1"
  CLOUDFLARE_API_TOKEN=$(cat "$CF_RULE_TOKEN_FILE") \
    CF_ZONE_NAME="$CF_ZONE_NAME" CF_TEST_HOST="$CF_HOST" CF_TEST_PATH="/xhttp" \
    CF_MARKER="$CF_MARKER" CF_RULE_STATE="$DIR/cf-rule-state.json" \
    python3 "$CF_RULE_TOOL" apply || fail "Transform Rule apply failed"
  rule_applied=1
  echo "CF_TRANSFORM_RULE_APPLIED"
fi

"$XRAY" run -c "$DIR/xray-client.json" > "$DIR/xray-client.out" 2>&1 & pids+=($!)
for _ in $(seq 1 100); do
  python3 -c "import socket; socket.create_connection(('127.0.0.1',$SOCKS),0.2).close()" 2>/dev/null && break
  sleep 0.1
done
python3 -c "import socket; socket.create_connection(('127.0.0.1',$SOCKS),0.2).close()" 2>/dev/null || fail "Xray client did not start"

if [ "$CLIENT" = "mihomo" ]; then
  mihomo_headers="        $CF_MARKER: \"1\""
  if [ -n "$SPOOF_XFF" ]; then
    mihomo_headers="$mihomo_headers"$'\n'"        X-Forwarded-For: \"$SPOOF_XFF\""
  fi
  cat > "$DIR/mihomo.yaml" <<EOF
mixed-port: 28883
allow-lan: false
mode: rule
log-level: info
proxies:
  - name: cf-fallback
    type: vless
    server: $CF_EDGE_IP
    port: 443
    uuid: $UUID
    network: xhttp
    tls: true
    servername: $CF_HOST
    udp: false
    encryption: $client_encryption
    xhttp-opts:
      path: /xhttp
      mode: stream-up
      host: $CF_HOST
      headers:
$mihomo_headers
rules:
  - MATCH,cf-fallback
EOF
  echo "MIHOMO_READY config=$DIR/mihomo.yaml done=$DIR/client-done"
  for _ in $(seq 1 "$MIHOMO_WAIT"); do
    [ -f "$DIR/client-done" ] && break
    sleep 1
  done
  [ -f "$DIR/client-done" ] || fail "Mihomo client did not signal completion"
else
python3 -c "open('$DIR/expect','wb').write(b'x'*200000+b'END')"
ok=0
for attempt in 1 2 3 4 5; do
  if curl -sS --max-time 60 --socks5-hostname "127.0.0.1:$SOCKS" "http://127.0.0.1:$HTTP_PORT/" \
    -o "$DIR/get.bin" -w '%{http_code}' > "$DIR/curl-code" 2> "$DIR/curl.err"; then
    ok=1
    break
  fi
  echo "CF_GET_ATTEMPT_FAIL $attempt http=$(cat "$DIR/curl-code" 2>/dev/null) err=$(tail -n 3 "$DIR/curl.err" 2>/dev/null)" >&2
  sleep 5
done
[ "$ok" = 1 ] || fail "GET through Cloudflare failed http=$(cat "$DIR/curl-code" 2>/dev/null) err=$(tail -n 5 "$DIR/curl.err" 2>/dev/null)"
cmp -s "$DIR/expect" "$DIR/get.bin" || fail "GET body mismatch"
fi
sleep 5

real_ip=${EXPECT_IP:-$(curl -sS --max-time 15 https://www.cloudflare.com/cdn-cgi/trace | sed -n 's/^ip=//p' | head -n 1)}
[ -n "$real_ip" ] || fail "could not determine real client IP"
python3 - "$DIR/reports.log" "$EXPECT" "$real_ip" "${SPOOF_XFF:-}" <<'PY'
import json
import sys

path, expect, real_ip, spoof = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4]
ips = set()
for line in open(path, encoding="utf-8"):
    if not line.startswith("/api/v1/server/UniProxy/alive "):
        continue
    payload = json.loads(line.split(" ", 1)[1])
    for values in payload.values():
        ips.update(values)
assert "127.0.0.1" not in ips, f"loopback reported: {ips}"
if expect == "real":
    assert real_ip in ips, f"real IP {real_ip} not reported: {ips}"
    if spoof:
        assert spoof not in ips, f"spoofed XFF {spoof} was trusted: {ips}"
elif expect == "spoof":
    assert spoof and spoof in ips, f"spoofed XFF {spoof} not reported: {ips}"
else:
    raise AssertionError(f"unknown EXPECT {expect}")
print("CF_REAL_IP_ASSERT_OK", expect, "reported_count", len(ips))
PY

echo "CF_FALLBACK_E2E_PASS host=$CF_HOST expect=$EXPECT spoof=${SPOOF_XFF:-none}"

if [ "$IDLE_SECS" -gt 0 ] 2>/dev/null; then
  python3 - "$SOCKS" "$HOLD_PORT" "$IDLE_SECS" "$DIR/idle-result" > "$DIR/idle-client.out" 2>&1 <<'PY' &
import socket, struct, sys, time

socks_port, target_port, idle, result = int(sys.argv[1]), int(sys.argv[2]), int(sys.argv[3]), sys.argv[4]
try:
    client = socket.create_connection(("127.0.0.1", socks_port), timeout=10)
    client.sendall(b"\x05\x01\x00")
    assert client.recv(2) == b"\x05\x00"
    client.sendall(b"\x05\x01\x00\x01" + socket.inet_aton("127.0.0.1") + struct.pack(">H", target_port))
    reply = client.recv(10)
    assert reply[:2] == b"\x05\x00", reply
    client.sendall(b"ping")
    assert client.recv(4) == b"pong"
    start = time.time()
    time.sleep(idle)
    client.settimeout(30)
    client.sendall(b"ping")
    assert client.recv(5) == b"pong2"
    with open(result, "w", encoding="utf-8") as handle:
        handle.write(f"OK {time.time() - start:.1f}")
except Exception as error:
    with open(result, "w", encoding="utf-8") as handle:
        handle.write(f"FAIL {error}")
PY
  pids+=($!)
  for _ in $(seq 1 $((IDLE_SECS + 60))); do
    [ -f "$DIR/idle-result" ] && break
    sleep 1
  done
  [ -f "$DIR/idle-result" ] || fail "idle connection result timeout"
  grep -q '^OK ' "$DIR/idle-result" || fail "idle connection failed: $(cat "$DIR/idle-result")"
  echo "CF_IDLE_OK secs=$IDLE_SECS $(cat "$DIR/idle-result")"
fi

if [ "$SOAK_MB" -gt 0 ] 2>/dev/null; then
  bytes=$((SOAK_MB * 1024 * 1024))
  head -c "$bytes" /dev/urandom > "$DIR/upload.bin"
  start=$(date +%s)
  curl -sS --max-time 600 --socks5-hostname "127.0.0.1:$SOCKS" \
    "https://speed.cloudflare.com/__down?bytes=$bytes" -o "$DIR/download.bin" \
    || fail "soak download failed"
  elapsed=$(( $(date +%s) - start ))
  downloaded=$(wc -c < "$DIR/download.bin")
  [ "$downloaded" -eq "$bytes" ] || fail "soak download size mismatch expected=$bytes actual=$downloaded"
  echo "CF_SOAK_DOWNLOAD_OK mb=$SOAK_MB secs=$elapsed"
  start=$(date +%s)
  curl -sS --max-time 600 --socks5-hostname "127.0.0.1:$SOCKS" \
    --data-binary "@$DIR/upload.bin" "https://speed.cloudflare.com/__up" -o "$DIR/upload.out" \
    || fail "soak upload failed"
  elapsed=$(( $(date +%s) - start ))
  echo "CF_SOAK_UPLOAD_OK mb=$SOAK_MB secs=$elapsed"
fi

kill "$cf_pid" 2>/dev/null || true
wait "$cf_pid" 2>/dev/null || true
sleep 1
tunnel_stopped=1
cloudflared tunnel delete -f "$CF_TUNNEL" > "$DIR/tunnel-delete.out" 2>&1 || fail "tunnel delete failed"
