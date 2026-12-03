# Final2 Linux e2e evidence (build-host)

- Date: 2026-12-04
- Source: current working tree (HEAD `c5925a4` + uncommitted fixes), packaged without `.git`/`target`
- Source archive SHA-256: `06471f6658a9359985f99406e9911c6476fe93379ccc7e697e730a8831d41de1`
- Script SHA-256: `1e41aeb7f25a324f77eddc748b25c16f7c0e06cd1a3a1c8a2e5a123b1f1a4709`
- Remote archive/script SHA-256: same values
- Host: build-host, x86_64, 32 vCPU; rustc/cargo 1.100.1; Python 3.14.4; Xray 26.11.9; iptables 1.8.11 (nf_tables); iproute2 6.19.0
- Build: `cargo build --workspace` (debug) exit 0; `v2node-rust --version` = `0.2.3-rc1`
- Linux `cargo test --workspace`: **209 passed / 0 failed / 1 ignored**（上一轮记录）
- `BIN=/opt/v2node-final2/target/debug`

## Final stock run (current script, no extra precondition)

```bash
cd /opt/v2node-final2
BIN=/opt/v2node-final2/target/debug bash tests/e2e_resilience.sh
```

Result: **rc=0, dns=pass**:

```text
BILLING_OK accepted=1 bytes=20000
RESILIENCE_E2E_DNS_PASS elapsed_ms=540
RESILIENCE_E2E_DNS_MODE: iptables
RESILIENCE_E2E_PASS dns=pass dir=/tmp/v2node-e2e-resilience
```

- SIGTERM 1.828387s; WS half-close tail hex match yes.
- push statuses `429,200,200,200`; bodies `20000,20000,200000,200000`; accepted 420000.
- residual `users=1 bytes=200000` (main shutdown), 59 bytes at final cleanup.
- Cleanup verified: hosts clean, no lo aliases, no route, no iptables rule.

## Previous script version (historical)

The previous version without the `.1` lo alias produced `PASS_WITH_SKIP` (first=198.18.255.2); the current script fixes it by adding both `.1/.2` aliases.

## 12 existing e2e scripts (all rc=0)

`e2e.sh` (`PANEL=28080`), `e2e_limits.sh`, `e2e_config.sh`, `e2e_report.sh`, `e2e_tls.sh`, `e2e_encryption.sh`, `e2e_acme.sh`, `xhttp_gateway_e2e.sh`, `xhttp_two_user.sh`, `xhttp_scale.sh`, `interop_xray.sh`, `xhttp_real_ip.sh`.

Markers: `E2E_PASS requests=20 reports=4`; `LIMITS_E2E_PASS elapsed_ms=1103 reports=4`; `CONFIG_E2E_PASS log2=109`; `REPORT_E2E_PASS total=36000 pushes=3 alive=7`; `TLS_E2E_PASS requests=36`; `ENC_E2E_PASS`; `ACME_E2E_PASS http_cert=2063 dns_cert=2067 cf_calls=3`; `XHTTP_GATEWAY_PASS`; `XHTTP_TWO_USER_PASS mode=packet-up`; `XHTTP_SCALE_PASS levels=100 1000 5000 restart=0 rust_restart=0 batch=0`; `INTEROP_ALL_PASS`; `XHTTP_REAL_IP_FAIL_CLOSED_OK` + `XHTTP_REAL_IP_PASS mode=stream-up tls=0`.

## XHTTP loopback

- default (UDP included): rc=1, UDP timeouts, known XUDP/mux No-Go.
- `SKIP_UDP=1`: packet-up / stream-up / stream-one all `XHTTP_LOOPBACK_SMOKE_PASS`.

## Previous `e2e_resilience.sh` stock run (historical, old script)

```bash
cd /opt/v2node-final2
BIN=/opt/v2node-final2/target/debug bash tests/e2e_resilience.sh
```

Result: rc=0 but **incomplete**:

```text
BILLING_OK accepted=1 bytes=20000
RESILIENCE_E2E_SKIP: dns-race (resolver order is not deterministic (first=198.18.255.2))
RESILIENCE_E2E_DNS_MODE: iptables
RESILIENCE_E2E_PASS_WITH_SKIP dns=skip reason="resolver order is not deterministic (first=198.18.255.2)"
```

Diagnosis:

- first=198.18.255.2 (usable), mode=iptables; iptables/ip/getent available, iptables DROP inserted and `.2` lo alias added successfully.
- Cause: only the usable `.2` address is added to `lo`; RFC 6724 prefers the local address, so `getent ahostsv4` returns `.2` first for both hosts line orders.
- Controlled check: with both `.1` and `.2` added to `lo`, `getent` follows hosts line order (`.1` first when written first).

Other stock-run sections:

- 429/billing: `BILLING_OK accepted=1 bytes=20000`; 4 push requests (≤8); statuses for the 20000-byte window `429,200`.
- SIGTERM: node log `shutdown signal received → node runtime stopped` = **1.822715 s** (limit 4+3 s).
- WS half-close: `tail.hex` contains `TAIL-1234TAIL-5678-MORE` (hex match yes).
- Residual counters: `users=1 bytes=200000` (plus 39 bytes at final cleanup shutdown).

## Root run with the missing DNS precondition

Pre-added `198.18.255.1/32 dev lo` (same script and command; this is the fixture line the script should add itself), then:

```text
BILLING_OK accepted=1 bytes=20000
RESILIENCE_E2E_DNS_PASS elapsed_ms=533
RESILIENCE_E2E_DNS_MODE: iptables
RESILIENCE_E2E_PASS dns=pass dir=/tmp/v2node-e2e-resilience
```

- SIGTERM: **1.827802 s**.
- WS half-close: tail hex match yes.
- Node log proves blackhole-first staging: `tcp connect attempt` to `.1`, then `.2` about 301.9 ms later; second cached probe repeats `.1` / `.2`.
- Push statuses `['429','200','200','200']`; bodies `[20000,20000,200000,200000]`; accepted bytes 420000 (= 429-window 20000 + SIGTERM upload 200000 + download 200000).
- Residual flush: `users=1 bytes=200000`; no spool file after successful drain.

This proved the product path under a manual precondition; the current shipped script now adds both aliases itself and the final stock run above passes with `dns=pass`.

## Hygiene

- `/etc/hosts` clean; no `v2node-e2e-resilience`, `dns-race-e2e` or `acme-test` entries.
- `iptables` DROP rule, blackhole route and `lo` aliases removed (`NO_IPTABLES_RULE`, `NO_ROUTE`, `NO_LO_ALIAS`).
- Redaction: actual `node.log` had 2 UUID-bearing lines; script redaction leaves 0. Stock and pass stdout logs have 0 UUID lines.
- Raw logs and test directories removed after evidence collection; only pre-existing `/tmp/v2node-capability-*` remains.
