#!/usr/bin/env python3
"""Manage the temporary Cloudflare Transform Rule used by XHTTP real-IP tests.

The tool never prints the API token. It creates or updates one rule scoped to
CF_TEST_HOST + CF_TEST_PATH, preserving all other rules in the phase ruleset.
"""
import argparse
import json
import os
import sys
import urllib.error
import urllib.request

API_BASE = os.environ.get("CF_API_BASE", "https://api.cloudflare.com/client/v4").rstrip("/")
TOKEN = os.environ.get("CLOUDFLARE_API_TOKEN", "")
ZONE_NAME = os.environ.get("CF_ZONE_NAME", "")
TEST_HOST = os.environ.get("CF_TEST_HOST", "")
PATH_PREFIX = os.environ.get("CF_TEST_PATH", "/xhttp")
MARKER = os.environ.get("CF_MARKER", "")
RULE_MODE = os.environ.get("CF_RULE_MODE", "remove_xff")
STATE_PATH = os.environ.get("CF_RULE_STATE", "/tmp/wxmuma-cf-xhttp-rule.json")
PHASE = "http_request_late_transform"
REF = "wxmuma_xhttp_real_ip"


def fail(message):
    print(f"ERROR: {message}", file=sys.stderr)
    raise SystemExit(1)


def api(method, path, body=None):
    data = None
    if body is not None:
        data = json.dumps(body).encode()
    request = urllib.request.Request(
        API_BASE + path,
        data=data,
        method=method,
        headers={
            "Authorization": f"Bearer {TOKEN}",
            "Content-Type": "application/json",
        },
    )
    try:
        with urllib.request.urlopen(request, timeout=20) as response:
            return response.status, json.loads(response.read().decode())
    except urllib.error.HTTPError as error:
        raw = error.read().decode(errors="replace")
        try:
            payload = json.loads(raw)
        except json.JSONDecodeError:
            payload = {"success": False, "errors": [{"message": raw[:200]}]}
        return error.code, payload
    except urllib.error.URLError as error:
        fail(f"Cloudflare API unreachable: {error.reason}")


def require_env():
    if not TOKEN:
        fail("CLOUDFLARE_API_TOKEN is required")
    if not ZONE_NAME:
        fail("CF_ZONE_NAME is required")
    if not MARKER:
        fail("CF_MARKER is required")
    if any(char in TEST_HOST for char in '"\n\r') or not TEST_HOST:
        fail("CF_TEST_HOST is invalid")
    if any(char in PATH_PREFIX for char in '"\n\r') or not PATH_PREFIX.startswith("/"):
        fail("CF_TEST_PATH must start with / and contain no quotes")
    if any(char not in "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-" for char in MARKER):
        fail("CF_MARKER must be an HTTP header token")


def verify_token():
    status, payload = api("GET", "/user/tokens/verify")
    if status == 401 and TOKEN.startswith("cfat_"):
        # New cfat_ tokens may reject this endpoint; zone lookup below is the
        # authoritative check for the requested zone.
        print("NOTE: cfat_ token does not support /user/tokens/verify; using zone lookup")
        return
    if status != 200 or not payload.get("success"):
        fail("Cloudflare token verification failed")
    if payload.get("result", {}).get("status") != "active":
        fail("Cloudflare token is not active")


def find_zone_id():
    status, payload = api("GET", f"/zones?name={ZONE_NAME}")
    if status != 200 or not payload.get("success"):
        fail("Cloudflare zone lookup failed")
    zones = payload.get("result") or []
    if not zones:
        fail(f"zone not found: {ZONE_NAME}")
    return zones[0]["id"]


def find_ruleset(zone_id):
    status, payload = api("GET", f"/zones/{zone_id}/rulesets/phases/{PHASE}/entrypoint")
    if status == 404:
        return None
    if status == 200 and not payload.get("success"):
        errors = payload.get("errors") or []
        if any(error.get("code") == 10003 for error in errors):
            return None
    if status != 200 or not payload.get("success"):
        fail("Cloudflare ruleset lookup failed")
    return payload["result"]


def rule_expression():
    return f'(http.host eq "{TEST_HOST}" and starts_with(http.request.uri.path, "{PATH_PREFIX}"))'


def build_rule():
    headers = {MARKER: {"operation": "set", "value": "1"}}
    if RULE_MODE == "remove_xff":
        headers["X-Forwarded-For"] = {"operation": "remove"}
    elif RULE_MODE == "custom_header":
        headers["X-Wxmuma-Real-IP"] = {
            "operation": "set",
            "expression": "to_string(ip.src)",
        }
    else:
        fail(f"unknown CF_RULE_MODE {RULE_MODE}")
    return {
        "ref": REF,
        "description": "wxmuma XHTTP trusted real-IP test",
        "expression": rule_expression(),
        "action": "rewrite",
        "action_parameters": {"headers": headers},
    }


def save_state(state):
    with open(STATE_PATH, "w", encoding="utf-8") as handle:
        json.dump(state, handle, separators=(",", ":"))
    os.chmod(STATE_PATH, 0o600)


def load_state():
    try:
        with open(STATE_PATH, encoding="utf-8") as handle:
            return json.load(handle)
    except FileNotFoundError:
        return None


def apply_rule():
    require_env()
    verify_token()
    zone_id = find_zone_id()
    existing = find_ruleset(zone_id)
    rule = build_rule()
    if existing is None:
        status, payload = api(
            "POST",
            f"/zones/{zone_id}/rulesets",
            {
                "name": "Zone-level Late Transform Ruleset",
                "kind": "zone",
                "phase": PHASE,
                "rules": [rule],
            },
        )
        if status not in (200, 201) or not payload.get("success"):
            fail("Cloudflare ruleset creation failed")
        ruleset = payload["result"]
        created = True
    else:
        rules = [item for item in existing.get("rules", []) if item.get("ref") != REF]
        rules.append(rule)
        status, payload = api(
            "PUT",
            f"/zones/{zone_id}/rulesets/{existing['id']}",
            {"rules": rules},
        )
        if status != 200 or not payload.get("success"):
            fail("Cloudflare ruleset update failed")
        ruleset = payload["result"]
        created = False
    save_state(
        {
            "zone_id": zone_id,
            "ruleset_id": ruleset["id"],
            "created": created,
            "ref": REF,
            "host": TEST_HOST,
            "path": PATH_PREFIX,
        }
    )
    print(f"APPLIED ref={REF} ruleset={ruleset['id']} host={TEST_HOST} path={PATH_PREFIX}")


def cleanup_rule():
    if not TOKEN or not ZONE_NAME:
        fail("CLOUDFLARE_API_TOKEN and CF_ZONE_NAME are required")
    state = load_state()
    zone_id = state["zone_id"] if state else find_zone_id()
    ruleset_id = state["ruleset_id"] if state else None
    if ruleset_id is None:
        existing = find_ruleset(zone_id)
        if existing is None:
            print("CLEAN no ruleset")
            return
        ruleset_id = existing["id"]
        state = {"created": False}
    status, payload = api("GET", f"/zones/{zone_id}/rulesets/{ruleset_id}")
    if status == 404:
        print("CLEAN already absent")
        if state:
            os.unlink(STATE_PATH) if os.path.exists(STATE_PATH) else None
        return
    if status != 200 or not payload.get("success"):
        fail("Cloudflare ruleset read failed")
    remaining = [item for item in payload["result"].get("rules", []) if item.get("ref") != REF]
    if state.get("created") and not remaining:
        status, payload = api("DELETE", f"/zones/{zone_id}/rulesets/{ruleset_id}")
        if status != 200 or not payload.get("success"):
            fail("Cloudflare ruleset deletion failed")
        print(f"CLEAN deleted ruleset={ruleset_id}")
    else:
        status, payload = api(
            "PUT",
            f"/zones/{zone_id}/rulesets/{ruleset_id}",
            {"rules": remaining},
        )
        if status != 200 or not payload.get("success"):
            fail("Cloudflare ruleset cleanup update failed")
        print(f"CLEAN ref={REF} ruleset={ruleset_id} remaining={len(remaining)}")
    if os.path.exists(STATE_PATH):
        os.unlink(STATE_PATH)


def show_rule():
    if not TOKEN or not ZONE_NAME:
        fail("CLOUDFLARE_API_TOKEN and CF_ZONE_NAME are required")
    zone_id = find_zone_id()
    existing = find_ruleset(zone_id)
    if existing is None:
        print("SHOW no ruleset")
        return
    for item in existing.get("rules", []):
        print(
            "RULE ref={} description={!r} expression={!r}".format(
                item.get("ref"), item.get("description"), item.get("expression")
            )
        )


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("action", choices=["apply", "cleanup", "show"])
    args = parser.parse_args()
    if args.action == "apply":
        apply_rule()
    elif args.action == "cleanup":
        cleanup_rule()
    else:
        show_rule()


if __name__ == "__main__":
    main()
