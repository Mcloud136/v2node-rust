#!/usr/bin/env python3
"""Minimal Cloudflare Rulesets mock for offline testing of the rule tool."""
import argparse
import json
import os
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlparse

ZONE_ID = "zone-123"
RULESET_ID = "rs-1"
PHASE = "http_request_late_transform"


class State:
    ruleset = None
    next_rule = 1


class Handler(BaseHTTPRequestHandler):
    log_path = ""
    state = State()

    def _log(self, line):
        with open(self.log_path, "a", encoding="utf-8") as handle:
            handle.write(line + "\n")

    def _json(self, payload, status=200):
        body = json.dumps(payload, separators=(",", ":")).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def _ok(self, result):
        self._json({"success": True, "errors": [], "messages": [], "result": result})

    def _rule_with_id(self, rule):
        item = dict(rule)
        item.setdefault("id", f"rule-{self.state.next_rule}")
        item.setdefault("version", "1")
        item.setdefault("last_updated", "2026-12-01T00:00:00Z")
        self.state.next_rule += 1
        return item

    def do_GET(self):
        parsed = urlparse(self.path)
        path = parsed.path.rstrip("/")
        self._log(
            f"GET {path} auth={'present' if self.headers.get('Authorization') else 'absent'}"
        )
        if path == "/client/v4/user/tokens/verify":
            self._ok({"id": "token-test", "status": "active"})
            return
        if path == "/client/v4/zones":
            name = parse_qs(parsed.query).get("name", [""])[0]
            self._ok([{"id": ZONE_ID, "name": name}])
            return
        if path == f"/client/v4/zones/{ZONE_ID}/rulesets/phases/{PHASE}/entrypoint":
            if self.state.ruleset is None:
                self._json(
                    {"success": False, "errors": [{"code": 81044, "message": "not found"}]},
                    404,
                )
            else:
                self._ok(self.state.ruleset)
            return
        if path == f"/client/v4/zones/{ZONE_ID}/rulesets/{RULESET_ID}":
            if self.state.ruleset is None:
                self._json({"success": False, "errors": []}, 404)
            else:
                self._ok(self.state.ruleset)
            return
        self._json({"success": False, "errors": [{"message": "not found"}]}, 404)

    def do_POST(self):
        parsed = urlparse(self.path)
        path = parsed.path.rstrip("/")
        length = int(self.headers.get("Content-Length", "0"))
        body = json.loads(self.rfile.read(length) or b"{}")
        self._log(f"POST {path} auth={'present' if self.headers.get('Authorization') else 'absent'}")
        if path == f"/client/v4/zones/{ZONE_ID}/rulesets":
            rules = [self._rule_with_id(rule) for rule in body.get("rules", [])]
            self.state.ruleset = {
                "id": RULESET_ID,
                "name": body.get("name", ""),
                "kind": body.get("kind", "zone"),
                "phase": body.get("phase", PHASE),
                "version": "1",
                "rules": rules,
            }
            self._ok(self.state.ruleset)
            return
        self._json({"success": False, "errors": [{"message": "not found"}]}, 404)

    def do_PUT(self):
        parsed = urlparse(self.path)
        path = parsed.path.rstrip("/")
        length = int(self.headers.get("Content-Length", "0"))
        body = json.loads(self.rfile.read(length) or b"{}")
        self._log(f"PUT {path} auth={'present' if self.headers.get('Authorization') else 'absent'}")
        if path == f"/client/v4/zones/{ZONE_ID}/rulesets/{RULESET_ID}":
            if self.state.ruleset is None:
                self._json({"success": False, "errors": []}, 404)
                return
            rules = []
            for rule in body.get("rules", []):
                if "id" in rule:
                    rules.append(rule)
                else:
                    rules.append(self._rule_with_id(rule))
            self.state.ruleset["rules"] = rules
            self.state.ruleset["version"] = str(int(self.state.ruleset["version"]) + 1)
            self._ok(self.state.ruleset)
            return
        self._json({"success": False, "errors": [{"message": "not found"}]}, 404)

    def do_DELETE(self):
        parsed = urlparse(self.path)
        path = parsed.path.rstrip("/")
        self._log(f"DELETE {path} auth={'present' if self.headers.get('Authorization') else 'absent'}")
        if path == f"/client/v4/zones/{ZONE_ID}/rulesets/{RULESET_ID}":
            self.state.ruleset = None
            self._ok({"id": RULESET_ID})
            return
        self._json({"success": False, "errors": [{"message": "not found"}]}, 404)

    def log_message(self, *_args):
        pass


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--port", type=int, default=18085)
    parser.add_argument("--dir", required=True)
    parser.add_argument("--seed", action="store_true")
    args = parser.parse_args()
    Handler.log_path = os.path.join(args.dir, "cloudflare-rules.log")
    open(Handler.log_path, "a", encoding="utf-8").close()
    if args.seed:
        rule = {
            "ref": "existing_rule",
            "id": "rule-0",
            "version": "1",
            "last_updated": "2026-12-01T00:00:00Z",
            "description": "existing production rule",
            "expression": '(http.host eq "keep.example")',
            "action": "rewrite",
            "action_parameters": {
                "headers": {"X-Keep": {"operation": "set", "value": "1"}}
            },
        }
        Handler.state.ruleset = {
            "id": RULESET_ID,
            "name": "Zone-level Late Transform Ruleset",
            "kind": "zone",
            "phase": PHASE,
            "version": "1",
            "rules": [rule],
        }
    server = ThreadingHTTPServer(("127.0.0.1", args.port), Handler)
    server.serve_forever()


if __name__ == "__main__":
    main()
