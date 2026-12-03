# Linux e2e evidence (Linux build host)

- Date: 2026-12-04 (local session), UTC run date in logs `2026-12-03/04`
- Source under test: working tree of `D:\workspace\v2node-rust` (HEAD `c5925a4` + uncommitted fix), packaged excluding `.git`/`target`
- Source archive SHA-256: `039a321f3b80a56653db702b2d3b58e4c5765ba7ae406a4aa0a72f39d69725ef`
- Remote archive SHA-256: same value (verified on host)
- Host: build-host, x86_64 Linux, 32 vCPU; rustc/cargo 1.100.1; Python 3.14.4; Xray 26.11.9
- Build: `cargo build --workspace` (debug, `/opt/v2node-rust-acceptance/src/target/debug`), exit 0; `v2node-rust --version` = `0.2.3-rc1`

All scripts are the repository's unmodified files. `BIN=/opt/v2node-rust-acceptance/src/target/debug`.

## Passed

| Script | Command notes | Observed result |
|---|---|---|
| `tests/e2e.sh` | `PANEL=28080` (18080 occupied by unrelated `weed`) | `E2E_PASS pid=... requests=20 reports=4` |
| `tests/e2e_tls.sh` | default | `TLS_E2E_PASS pid=... requests=36` |
| `tests/e2e_limits.sh` | default | `LIMITS_E2E_PASS pid=... elapsed_ms=1102 reports=4` |
| `tests/e2e_config.sh` | default | `CONFIG_E2E_PASS pid=... log2=100` |
| `tests/e2e_report.sh` | default | `REPORT_E2E_PASS total=36000 pushes=3 alive=7` |
| `tests/e2e_encryption.sh` | default | `ENC_E2E_PASS pid=...` |
| `tests/e2e_acme.sh` | Pebble + mock Cloudflare | `ACME_E2E_PASS http_cert=2063 dns_cert=2067 cf_calls=3` |
| `tests/xhttp_gateway_e2e.sh` | Xray 26.11.9 | `XHTTP_GATEWAY_PASS` |
| `tests/xhttp_two_user.sh` | Xray 26.11.9, packet-up | `XHTTP_TWO_USER_PASS mode=packet-up` |
| `tests/xhttp_scale.sh` | Xray 26.11.9, packet-up | `XHTTP_SCALE_PASS levels=100 1000 5000 restart=0 rust_restart=0 batch=0` |
| `tests/interop_xray.sh` | Xray 26.11.9 | `INTEROP_ALL_PASS` |
| `tests/xhttp_real_ip.sh` | stream-up | `XHTTP_REAL_IP_FAIL_CLOSED_OK` + `XHTTP_REAL_IP_PASS mode=stream-up tls=0` |
| `tests/xhttp_loopback_smoke.sh` | `SKIP_UDP=1`, MODE=packet-up / stream-up / stream-one | `XHTTP_LOOPBACK_SMOKE_PASS` for all three modes |

## Failed (known pre-existing, reproduced on baseline)

`tests/xhttp_loopback_smoke.sh` with its default `SKIP_UDP=0`:

- Result: exit 1; UDP echo step times out.
- Node log: `connection closed with error ... error=unsupported VLESS address type 0`
- Xray server log: `received request for tcp:v1.mux.cool:0` -> `common/mux: received request for udp:...` -> VLESS outbound to the Rust node.
- Baseline reproduction: built `c5925a4` cleanly in `/opt/v2node-baseline` from `git archive c5925a4`; the same script fails identically (`unsupported VLESS address type 0`), and passes with `SKIP_UDP=1`.
- Pre-existing record: `docs/benchmark-results/2026-11-30-xhttp-loopback-poc.md` documents the same XUDP/mux -> Rust `address type 0` gate as No-Go; commit `2b01a59` records the UDP gate failure.
- Conclusion: not a regression of the 0.2.3-rc1 optimization batch; XHTTP UDP/mux adaptation remains out of scope. The acceptance plan §4.3 lists this script without `SKIP_UDP`, so the strict "all scripts succeed" criterion is not met; TCP/HTTP paths pass in all three XHTTP modes with the documented `SKIP_UDP=1` invocation.

## Other notes

- No panic markers were found in the captured script logs. `XHTTP_REAL_IP_FAIL_CLOSED_OK` is an expected negative-security assertion, not a failure.
- Raw node logs and test state contain test-only UUIDs and were intentionally not copied into the repository.
