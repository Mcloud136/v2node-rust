#!/bin/bash
# Offline test for the Cloudflare Transform Rule tool (no real API calls).
set -euo pipefail

DIR=$(mktemp -d /tmp/wxmuma-cf-rule.XXXXXX)
SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
TOOL="$SCRIPT_DIR/../script/cloudflare_transform_rule.py"
MOCK="$SCRIPT_DIR/mock_cloudflare_rules.py"
PORT=28795
STATE="$DIR/state.json"

pids=()
cleanup() {
  for pid in "${pids[@]:-}"; do
    kill "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
  done
  rm -rf "$DIR"
}
trap cleanup EXIT

fail() {
  echo "CF_RULE_MOCK_FAIL: $*"
  cat "$DIR/mock.out" 2>/dev/null || true
  cat "$DIR/cloudflare-rules.log" 2>/dev/null || true
  exit 1
}

python3 "$MOCK" --port "$PORT" --dir "$DIR" --seed > "$DIR/mock.out" 2>&1 &
pids+=($!)
for _ in $(seq 1 50); do
  curl -s --max-time 1 "http://127.0.0.1:$PORT/client/v4/user/tokens/verify" >/dev/null 2>&1 && break
  sleep 0.1
done

export CF_API_BASE="http://127.0.0.1:$PORT/client/v4"
export CLOUDFLARE_API_TOKEN="test-token-not-real"
export CF_ZONE_NAME="wxmuma.cc.cd"
export CF_TEST_HOST="xhttp-rule-test.wxmuma.cc.cd"
export CF_TEST_PATH="/xhttp"
export CF_MARKER="X-Wxmuma-Edge-Test"
export CF_RULE_STATE="$STATE"

python3 "$TOOL" apply > "$DIR/apply.out" || fail "apply failed"
grep -q "APPLIED" "$DIR/apply.out" || fail "apply output missing"
grep -q "wxmuma_xhttp_real_ip" "$DIR/apply.out" || fail "apply ref missing"
[ -f "$STATE" ] || fail "state file missing"
if stat -c '%a' "$STATE" >/dev/null 2>&1; then
  [ "$(stat -c '%a' "$STATE")" = "600" ] || fail "state file mode is not 600"
fi

python3 "$TOOL" apply > "$DIR/apply2.out" || fail "second apply failed"
python3 "$TOOL" show > "$DIR/show.out" || fail "show failed"
[ "$(grep -c "ref=wxmuma_xhttp_real_ip" "$DIR/show.out")" = "1" ] || fail "rule not idempotent"
grep -q "existing_rule" "$DIR/show.out" || fail "existing rule was lost"

python3 "$TOOL" cleanup > "$DIR/cleanup.out" || fail "cleanup failed"
grep -q "CLEAN" "$DIR/cleanup.out" || fail "cleanup output missing"
[ ! -f "$STATE" ] || fail "state file was not removed"
python3 "$TOOL" show > "$DIR/show2.out" || fail "show after cleanup failed"
grep -q "existing_rule" "$DIR/show2.out" || fail "existing rule was not preserved"
if grep -q "wxmuma_xhttp_real_ip" "$DIR/show2.out"; then
  fail "temporary rule still present"
fi

if grep -q "Bearer" "$DIR/cloudflare-rules.log"; then
  fail "mock log contains authorization header"
fi
grep -q "auth=present" "$DIR/cloudflare-rules.log" || fail "tool did not send authorization"

echo "CF_RULE_MOCK_PASS ruleset_preserved=1 idempotent=1 cleanup=1"
