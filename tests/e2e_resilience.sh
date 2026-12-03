#!/bin/bash
# Linux-only resilience assertions from docs/optimization-plan-2026-12-04.md §4.3:
#   1. 429 backoff: retry is safe, bounded and not dropped;
#   2. SIGTERM drain: in-flight session finishes, process exits within
#      DrainTimeoutSecs + ~3 s;
#   3. WS half-close: client tail uploaded after the origin FIN is delivered;
#   4. DNS race: a blackholed first address (iptables DROP when available,
#      otherwise an iproute2 blackhole route) plus a usable loopback-alias
#      second address connects via Happy Eyeballs (staged fallback or
#      immediate failover) and the node log proves the first attempt.
#      delay. Requires root, iproute2, getent and a writable /etc/hosts; when
#      the resolver order cannot be made deterministic the section reports
#      dns=skip and the summary is RESILIENCE_E2E_PASS_WITH_SKIP (never a bare
#      PASS).
#
# TEST-ONLY: random UUIDs, temp dir, no tokens/IPs in the printed summary.
set -euo pipefail

DIR=/tmp/v2node-e2e-resilience
SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
BIN=${BIN:-/opt/v2node-rust-target/debug}
NODE=$BIN/v2node-rust
MOCK=$SCRIPT_DIR/mock_panel.py
PROBE=$SCRIPT_DIR/vless_ws_probe.py
ORIGIN=$SCRIPT_DIR/e2e_origin.py
UUID1=$(python3 -c 'import uuid; print(uuid.uuid4())')
PORT=20021
PANEL=18091
HOST=hk2.wxmuma.cc.cd
HOSTS_TAG="v2node-e2e-resilience"
DNS_NAME="dns-race-e2e.test"
DNS_BLACKHOLE="198.18.255.1"
DNS_USABLE="198.18.255.2"
DNS_RESULT="skip"
DNS_SKIP_REASON="not attempted"
DNS_ADDR_BLACKHOLE_ADDED=0
DNS_ADDR_USABLE_ADDED=0
DNS_IPTABLES_ADDED=0
DNS_ROUTE_ADDED=0
NODE_PID=""
MOCK_PID=""
ORIGIN_PID=""

# Scrub identifiers before printing failure context: UUIDs (user/batch ids),
# batch-id headers, token/api_key/password/secret values (key=value, key: value,
# quoted JSON `"ApiKey": "..."`, and spaced `api_key = ...`) and full URLs.
redact() {
  sed -E \
    -e 's/[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}/<redacted-uuid>/g' \
    -e 's/("(token|api[_-]?key|password|secret)"[[:space:]]*:[[:space:]]*")[^"]*"/\1<redacted>"/Ig' \
    -e 's/(x-v2node-batch-id[=:][[:space:]]*)[^[:space:],;]+/\1<redacted>/Ig' \
    -e 's/((token|api[_-]?key|password|secret)[[:space:]]*=[[:space:]]*)"[^"]*"/\1"<redacted>"/Ig' \
    -e 's/((token|api[_-]?key|password|secret)[[:space:]]*=[[:space:]]*)[^[:space:],;&"]+/\1<redacted>/Ig' \
    -e 's/((token|api[_-]?key|password|secret)[=:][[:space:]]*)[^[:space:],;&]+/\1<redacted>/Ig' \
    -e 's#https?://[^[:space:]]+#<redacted-url>#g'
}

fail() {
  echo "RESILIENCE_E2E_FAIL: $*"
  echo "--- node.log (redacted) ---"
  tail -n 120 "$DIR/node.log" 2>/dev/null | redact || true
  echo "--- mock.out (redacted) ---"
  tail -n 40 "$DIR/mock.out" 2>/dev/null | redact || true
  exit 1
}

addr_on_lo() {
  ip -o -4 addr show dev lo 2>/dev/null | awk '{print $4}' | grep -qx "$1"
}

# Remove only what this run added: pre-existing aliases/rules are left alone.
# Aliases are exact /32 deletions on lo; the usable alias (origin bind target)
# is removed before the blackhole alias. Idempotent and safe from the EXIT trap.
dns_cleanup() {
  if [ "$DNS_IPTABLES_ADDED" -eq 1 ] \
      && command -v iptables >/dev/null 2>&1 && [ "$(id -u)" -eq 0 ]; then
    iptables -w -D OUTPUT -d "$DNS_BLACKHOLE/32" -j DROP 2>/dev/null || true
    DNS_IPTABLES_ADDED=0
  fi
  if command -v ip >/dev/null 2>&1 && [ "$(id -u)" -eq 0 ]; then
    if [ "$DNS_ROUTE_ADDED" -eq 1 ]; then
      ip route del blackhole "$DNS_BLACKHOLE/32" 2>/dev/null || true
      DNS_ROUTE_ADDED=0
    fi
    if [ "$DNS_ADDR_USABLE_ADDED" -eq 1 ]; then
      ip addr del "$DNS_USABLE/32" dev lo 2>/dev/null || true
      DNS_ADDR_USABLE_ADDED=0
    fi
    if [ "$DNS_ADDR_BLACKHOLE_ADDED" -eq 1 ]; then
      ip addr del "$DNS_BLACKHOLE/32" dev lo 2>/dev/null || true
      DNS_ADDR_BLACKHOLE_ADDED=0
    fi
  fi
}

cleanup() {
  [ -n "$ORIGIN_PID" ] && kill "$ORIGIN_PID" 2>/dev/null || true
  [ -n "$NODE_PID" ] && kill "$NODE_PID" 2>/dev/null || true
  [ -n "$MOCK_PID" ] && kill "$MOCK_PID" 2>/dev/null || true
  wait 2>/dev/null || true
  if [ -w /etc/hosts ] && grep -q "$HOSTS_TAG" /etc/hosts 2>/dev/null; then
    sed -i "/$HOSTS_TAG/d" /etc/hosts || true
  fi
  dns_cleanup
}
trap cleanup EXIT

rm -rf "$DIR"; mkdir -p "$DIR"

cat > "$DIR/config.json" <<EOF
{
  "Log": {"Level": "debug", "Output": "$DIR/node.log", "Access": "none", "Ansi": false},
  "Nodes": [{"ApiHost": "http://127.0.0.1:$PANEL", "NodeID": 1, "ApiKey": "test", "Timeout": 5, "RetryCount": 0}],
  "PprofPort": 0,
  "Runtime": {
    "ConfigWatchIntervalSecs": 1,
    "PanelConnectTimeoutSecs": 1,
    "PanelRequestTimeoutSecs": 2,
    "PanelRetryCount": 0,
    "PanelRetryBackoffMs": 100,
    "DefaultPullIntervalSecs": 2,
    "DefaultPushIntervalSecs": 2,
    "WsHandshakeTimeoutSecs": 4,
    "WsMaxHeaderBytes": 8192,
    "WsEarlyDataMaxBytes": 2048,
    "WsHeartbeatSecs": 0,
    "ConnectionIdleTimeoutSecs": 0,
    "DrainTimeoutSecs": 4,
    "TcpConnectTimeoutSecs": 2,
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
    "Email": "", "AccountDir": "$DIR/acme", "Http01Bind": "127.0.0.1:8080",
    "RenewBeforeDays": 30, "RenewCheckIntervalSecs": 86400,
    "DnsProvider": "cloudflare", "DnsEnv": {}, "DnsPropagationDelaySecs": 0,
    "CloudflareApiBase": "http://127.0.0.1:18084/client/v4", "RootCert": ""
  }
}
EOF

cat > "$DIR/state.json" <<EOF
{
  "etag": "1",
  "node": {
    "listen_ip": "127.0.0.1", "server_port": $PORT, "network": "ws",
    "network_settings": {"path": "/cdn-api", "headers": {"Host": "$HOST"}},
    "protocol": "vless", "tls": 1,
    "tls_settings": {"server_name": "$HOST", "cert_mode": "none"},
    "flow": "", "encryption": "",
    "trusted_x_forwarded_for": ["X-Forwarded-For"],
    "base_config": {"push_interval": 2, "pull_interval": 2, "node_report_min_traffic": 0, "device_online_min_traffic": 0},
    "routes": []
  },
  "users": {"users": [{"id": 1, "uuid": "$UUID1", "speed_limit": 0, "device_limit": 0}]},
  "alive": {"alive": {}}
}
EOF

start_mock() {
  python3 "$MOCK" --state "$DIR/state.json" --port "$PANEL" --dir "$DIR" >> "$DIR/mock.out" 2>&1 &
  MOCK_PID=$!
  for _ in $(seq 1 50); do
    if curl -s --max-time 1 "http://127.0.0.1:$PANEL/api/v2/server/config?node_type=v2node&node_id=1&token=test" >/dev/null 2>&1; then
      return 0
    fi
    sleep 0.1
  done
  fail "mock panel did not start"
}

start_node() {
  local before=0
  [ -f "$DIR/node.log" ] && before=$(grep -c "listener started" "$DIR/node.log" || true)
  "$NODE" --config "$DIR/config.json" >> "$DIR/node.out" 2>&1 &
  NODE_PID=$!
  for _ in $(seq 1 80); do
    local now=0
    [ -f "$DIR/node.log" ] && now=$(grep -c "listener started" "$DIR/node.log" || true)
    [ "$now" -gt "$before" ] && return 0
    sleep 0.2
  done
  fail "node listener did not start"
}

start_origin() {
  local mode=$1
  shift
  local port_file="$DIR/origin-${mode}.port"
  rm -f "$port_file"
  python3 "$ORIGIN" --mode "$mode" --port-file "$port_file" "$@" >> "$DIR/origin.out" 2>&1 &
  ORIGIN_PID=$!
  for _ in $(seq 1 50); do
    if [ -s "$port_file" ]; then
      ORIGIN_PORT=$(cat "$port_file")
      return 0
    fi
    sleep 0.1
  done
  fail "origin ($mode) did not start"
}

probe() {
  python3 "$PROBE" --url "ws://127.0.0.1:$PORT/cdn-api" --host "$HOST" --uuid "$UUID1" "$@"
}

start_mock
start_node

# ---------- 1. 429 backoff: safe retry, bounded request count ----------
start_origin echo
touch "$DIR/fail_push_429"
probe --target "127.0.0.1:$ORIGIN_PORT" --payload-size 10000 > "$DIR/probe429.out" 2>&1 \
  || fail "probe through the 429 window failed"
grep -q "WS_PROBE_OK" "$DIR/probe429.out" || fail "429-window probe did not finish"
FOUND=0
for _ in $(seq 1 40); do
  if grep -q "keeping it for retry" "$DIR/node.log"; then FOUND=1; break; fi
  sleep 0.25
done
[ "$FOUND" -eq 1 ] || fail "429 outcome was not classified as retryable"
grep -q "retry_in_secs" "$DIR/node.log" || fail "429 retry backoff was not scheduled"
# Push interval is 2 s with 429 backoff of 2/4/8 s: the retry storm must stay
# bounded (well under one request per second).
PUSHES=$(grep -c "UniProxy/push" "$DIR/requests.log" || true)
[ "$PUSHES" -le 8 ] || fail "429 retries are unbounded: $PUSHES push requests"
rm -f "$DIR/fail_push_429"
ACCEPTED=0
for _ in $(seq 1 60); do
  if awk '$2 ~ /UniProxy\/push/ && $3 == "200" { found=1 } END { exit !found }' \
      "$DIR/requests.log" 2>/dev/null; then
    ACCEPTED=1
    break
  fi
  sleep 0.25
done
[ "$ACCEPTED" -eq 1 ] || fail "no accepted push after the 429 window"
kill -0 "$NODE_PID" 2>/dev/null || fail "node exited during the 429 recovery"
if grep -q "outcome is unknown; dropping the batch" "$DIR/node.log"; then
  fail "a definitely-not-sent batch was dropped"
fi
# Give a duplicate push a chance to appear, then assert exact-once billing:
# the request bodies are logged before the status decision, so pair the push
# requests with their bodies and sum only the 200 responses.
sleep 3
python3 - "$DIR/requests.log" "$DIR/reports.log" <<'PY'
import json
import sys

requests = []
for line in open(sys.argv[1], encoding="utf-8"):
    parts = line.split()
    if len(parts) == 3 and "/push" in parts[1]:
        requests.append(parts[2])
bodies = []
for line in open(sys.argv[2], encoding="utf-8"):
    path, _, body = line.rstrip("\n").partition(" ")
    if path.endswith("/push"):
        try:
            bodies.append(json.loads(body))
        except json.JSONDecodeError:
            pass
assert len(requests) == len(bodies), (len(requests), len(bodies))
accepted = 0
total = 0
for status, body in zip(requests, bodies):
    if status == "200":
        accepted += 1
        total += sum(int(value[0]) + int(value[1]) for value in body.values())
assert accepted == 1, f"expected exactly one accepted push, got {accepted}"
assert total == 20000, f"accepted push billed {total} bytes, expected 20000"
print("BILLING_OK accepted=1 bytes=20000")
PY
kill "$ORIGIN_PID" 2>/dev/null || true; wait "$ORIGIN_PID" 2>/dev/null || true; ORIGIN_PID=""

# ---------- 2. SIGTERM drain: in-flight session completes, exit is bounded ----------
start_origin echo --delay 2
probe --target "127.0.0.1:$ORIGIN_PORT" --payload-size 200000 --timeout 15 > "$DIR/probe-sigterm.out" 2>&1 &
PROBE_PID=$!
sleep 0.4
START_TS=$(date +%s)
kill -TERM "$NODE_PID"
wait "$PROBE_PID" || true
grep -q "WS_PROBE_OK" "$DIR/probe-sigterm.out" || fail "in-flight session was cut by SIGTERM"
for _ in $(seq 1 60); do
  kill -0 "$NODE_PID" 2>/dev/null || break
  sleep 0.25
done
kill -0 "$NODE_PID" 2>/dev/null && fail "node did not exit within the drain budget"
ELAPSED=$(( $(date +%s) - START_TS ))
[ "$ELAPSED" -le 7 ] || fail "SIGTERM exit took ${ELAPSED}s (drain_timeout 4s + margin)"
grep -q "node runtime stopped" "$DIR/node.log" || fail "shutdown did not finish cleanly"
wait "$NODE_PID" 2>/dev/null || true
NODE_PID=""
kill "$ORIGIN_PID" 2>/dev/null || true; wait "$ORIGIN_PID" 2>/dev/null || true; ORIGIN_PID=""

# ---------- 3. WS half-close: tail after origin FIN is delivered ----------
start_node
start_origin half-close --record "$DIR/tail.hex"
probe --mode half-close --target "127.0.0.1:$ORIGIN_PORT" --payload hello --timeout 10 \
  > "$DIR/probe-halfclose.out" 2>&1 || fail "half-close probe failed"
grep -q "WS_PROBE_OK" "$DIR/probe-halfclose.out" || fail "half-close probe did not finish"
TAIL_HEX=$(python3 - <<'PY'
print(b"TAIL-1234TAIL-5678-MORE".hex())
PY
)
FOUND=0
for _ in $(seq 1 40); do
  if [ -s "$DIR/tail.hex" ] && grep -qi "$TAIL_HEX" "$DIR/tail.hex"; then FOUND=1; break; fi
  sleep 0.25
done
[ "$FOUND" -eq 1 ] || fail "origin did not receive the post-FIN tail upload"
kill "$ORIGIN_PID" 2>/dev/null || true; wait "$ORIGIN_PID" 2>/dev/null || true; ORIGIN_PID=""

# ---------- 4. DNS race: blackhole first address + usable second address ----------
# Deterministic fixture:
#   * 198.18.255.1 -> loopback /32 alias + iptables OUTPUT DROP (preferred) or
#     an iproute2 blackhole route; the SYN is dropped;
#   * 198.18.255.2 -> loopback /32 alias, the origin binds it;
#   * /etc/hosts maps the test name to both, blackhole line first; both
#     addresses are local scope so RFC 6724 keeps the hosts-file order.
# The resolver order is verified with getent; if it cannot be made
# deterministic (or root/iproute2/hosts are unavailable) the section is
# skipped and the summary says PASS_WITH_SKIP, never a bare PASS.
dns_setup_ok=0
DNS_DROP_MODE=""
if [ "$(id -u)" -ne 0 ] || [ ! -w /etc/hosts ] \
    || ! command -v ip >/dev/null 2>&1 || ! command -v getent >/dev/null 2>&1; then
  DNS_SKIP_REASON="requires root, iproute2, getent and a writable /etc/hosts"
else
  dns_setup_ok=1
fi

# Both candidates must be local-scope /32 addresses on lo. Otherwise RFC 6724
# sorts the local usable address before the non-local blackhole one and getent
# can never return the blackhole first (observed on the stock sops run).
if [ "$dns_setup_ok" -eq 1 ] && ! addr_on_lo "$DNS_USABLE/32"; then
  if ip addr replace "$DNS_USABLE/32" dev lo 2>/dev/null; then
    DNS_ADDR_USABLE_ADDED=1
  else
    dns_setup_ok=0
    DNS_SKIP_REASON="cannot add the usable loopback alias"
  fi
fi
if [ "$dns_setup_ok" -eq 1 ] && ! addr_on_lo "$DNS_BLACKHOLE/32"; then
  if ip addr replace "$DNS_BLACKHOLE/32" dev lo 2>/dev/null; then
    DNS_ADDR_BLACKHOLE_ADDED=1
  else
    dns_setup_ok=0
    DNS_SKIP_REASON="cannot add the blackhole loopback alias"
  fi
fi

if [ "$dns_setup_ok" -eq 1 ]; then
  if command -v iptables >/dev/null 2>&1 \
      && iptables -w -I OUTPUT 1 -d "$DNS_BLACKHOLE/32" -j DROP 2>/dev/null; then
    # A real silent drop: the SYN is discarded, so the fallback is only
    # launched after HAPPY_EYEBALLS_DELAY and the elapsed bound is meaningful.
    DNS_IPTABLES_ADDED=1
    DNS_DROP_MODE="iptables"
  elif ip route replace blackhole "$DNS_BLACKHOLE/32" 2>/dev/null; then
    # Some kernels reject blackhole destinations immediately (EINVAL); that is
    # still a valid "first attempt failed" failover, so the lower bound is
    # conditional on the observed log (see below).
    DNS_ROUTE_ADDED=1
    DNS_DROP_MODE="route"
  else
    dns_setup_ok=0
    DNS_SKIP_REASON="cannot install an iptables DROP or a blackhole route"
  fi
fi

if [ "$dns_setup_ok" -eq 1 ]; then
  write_hosts() {
    sed -i "/$HOSTS_TAG/d" /etc/hosts
    printf '%s %s # %s\n%s %s # %s\n' \
      "$1" "$DNS_NAME" "$HOSTS_TAG" "$2" "$DNS_NAME" "$HOSTS_TAG" >> /etc/hosts
  }
  write_hosts "$DNS_BLACKHOLE" "$DNS_USABLE"
  DNS_FIRST=$(getent ahostsv4 "$DNS_NAME" | awk 'NR==1{print $1}')
  if [ "$DNS_FIRST" != "$DNS_BLACKHOLE" ]; then
    # Some libc/hosts combinations reorder; try the swapped line order once.
    write_hosts "$DNS_USABLE" "$DNS_BLACKHOLE"
    DNS_FIRST=$(getent ahostsv4 "$DNS_NAME" | awk 'NR==1{print $1}')
  fi
  if [ "$DNS_FIRST" != "$DNS_BLACKHOLE" ]; then
    DNS_SKIP_REASON="resolver order is not deterministic (first=$DNS_FIRST)"
  else
    start_origin echo --host "$DNS_USABLE"
    LOG_START=$(wc -l < "$DIR/node.log")
    START_MS=$(date +%s%3N)
    if probe --target "$DNS_NAME:$ORIGIN_PORT" --payload hello --timeout 8 \
        > "$DIR/probe-dns.out" 2>&1; then
      grep -q "WS_PROBE_OK" "$DIR/probe-dns.out" || fail "DNS race probe did not finish"
      ELAPSED_MS=$(( $(date +%s%3N) - START_MS ))
      # The usable candidate is only launched after HAPPY_EYEBALLS_DELAY
      # (300 ms). An instant success means the blackhole was not first, so the
      # lower bound is part of the assertion.
      DNS_LOG=$(tail -n +$((LOG_START + 1)) "$DIR/node.log")
      grep -q "tcp connect attempt.*$DNS_BLACKHOLE" <<<"$DNS_LOG" \
        || fail "node log does not prove the blackhole address was attempted first"
      if grep -q "tcp connect attempt failed.*$DNS_BLACKHOLE" <<<"$DNS_LOG"; then
        # The kernel rejected the blackhole destination immediately; Happy
        # Eyeballs fails over on error, so only the total budget applies.
        echo "RESILIENCE_E2E_DNS_NOTE: first address failed fast (failover path)"
      else
        # Silent drop: the usable candidate must only be launched after the
        # 300 ms staging delay, otherwise the first address was not tried.
        [ "$ELAPSED_MS" -ge 250 ] \
          || fail "DNS race connected without staging (${ELAPSED_MS}ms): usable address came first"
      fi
      [ "$ELAPSED_MS" -le 6000 ] || fail "DNS race exceeded one connect budget: ${ELAPSED_MS}ms"
      if probe --target "$DNS_NAME:$ORIGIN_PORT" --payload hello --timeout 8 \
          > "$DIR/probe-dns2.out" 2>&1; then
        grep -q "WS_PROBE_OK" "$DIR/probe-dns2.out" || fail "cached DNS probe did not finish"
      else
        fail "second (cached) DNS connection failed"
      fi
      DNS_RESULT="pass"
      echo "RESILIENCE_E2E_DNS_PASS elapsed_ms=$ELAPSED_MS"
    else
      fail "DNS race connection failed (blackhole first address + usable second)"
    fi
    kill "$ORIGIN_PID" 2>/dev/null || true; wait "$ORIGIN_PID" 2>/dev/null || true; ORIGIN_PID=""
  fi
fi
if [ "$DNS_RESULT" != "pass" ]; then
  echo "RESILIENCE_E2E_SKIP: dns-race ($DNS_SKIP_REASON)"
fi
sed -i "/$HOSTS_TAG/d" /etc/hosts 2>/dev/null || true
dns_cleanup
echo "RESILIENCE_E2E_DNS_MODE: ${DNS_DROP_MODE:-none}"

if [ "$DNS_RESULT" = "pass" ]; then
  echo "RESILIENCE_E2E_PASS dns=pass dir=$DIR"
else
  echo "RESILIENCE_E2E_PASS_WITH_SKIP dns=skip reason=\"$DNS_SKIP_REASON\" dir=$DIR"
fi
