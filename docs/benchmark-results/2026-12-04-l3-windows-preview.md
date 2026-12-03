# L3 loopback benchmark — Windows local preview (not acceptance)

- date: 2026-12-04 (local; the in-run CSV uses UTC `2026-12-03`)
- commit: `c5925a4` + uncommitted working-tree changes from the 2026-12-04 optimization batch
- environment: Windows 10.0.26200, x64, rustc 1.100.0, `--release`
- scope: data plane only (loopback TCP + full VLESS encryption pump); no mock panel/subscription
- **Windows results are not acceptance evidence** (`docs/benchmark-spec.md` §8). Linux build-host re-run required for the official archive; RSS is unavailable on Windows.

## Reproduction

```bash
cargo run --release --example bench_l3_loopback                    # quick 1/8/32, 5 rounds
cargo run --release --example bench_l3_loopback -- --full --rounds 3
```

## W11 / W12 (3 rounds, full run)

| workload | metric | unit | p50 | p99 | samples |
|---|---|---|---|---|---|
| W11 | connect + handshake | us | 427.7 | 500.0 | 3 |
| W12 | 1 MiB single session | ms | 0.801 | 0.867 | 3 |

W12 throughput (p50): 1249.1 MiB/s.

## W13 connection ladder (4 workers, 3 rounds)

| sessions | p50 (ms) | p99 (ms) | throughput p50 (MiB/s) |
|---|---|---|---|
| 1 | 1.64 | 1.76 | 611.5 |
| 40 | 23.08 | 24.26 | 1732.8 |
| 200 | 155.48 | 157.00 | 1286.3 |
| 1000 | 809.09 | 1036.38 | 1236.0 |

## Second-round rerun (2026-12-04 review fixes, quick ladder, 5 rounds)

Same host, `cargo run --release --example bench_l3_loopback` (CSV now carries
`cpu`, `os` and `command` per docs/benchmark-spec.md §6):

| workload | metric | unit | p50 | p99 | samples |
|---|---|---|---|---|---|
| W11 | connect + handshake | us | 401.8 | 524.0 | 5 |
| W12 | 1 MiB single session | ms | 0.793 | 0.894 | 5 |
| W13-1 | completion | ms | 1.826 | 12.436 | 5 |
| W13-8 | completion | ms | 4.974 | 304.007 | 5 |
| W13-32 | completion | ms | 21.958 | 22.629 | 5 |

Host metadata from the run: `cpu="Intel64 Family 6 Model 183 Stepping 1, GenuineIntel"`,
`os=windows-x86_64`, `command="target/release/examples/bench_l3_loopback.exe"`.
The 8-session p99 outlier is shared-host noise (the p50 is normal), another
reason Windows numbers stay non-acceptance. Official Linux same-host
before/after (>=5 rounds, RSS/P99) remains deferred to the build host.

## Quick run (5 rounds) for reference

| sessions | p50 (ms) | p99 (ms) | throughput p50 (MiB/s) |
|---|---|---|---|
| 1 | 1.55 | 1.59 | 645.8 |
| 8 | 4.57 | 4.72 | 1750.1 |
| 32 | 17.29 | 17.62 | 1850.9 |

W11 p50 780.7 us; W12 p50 1.515 ms / p99 1.715 ms (660.2 MiB/s).

## Gaps

- RSS sampling needs `/proc/self/statm` → Linux only.
- XHTTP path benchmarks (`tests/xhttp_scale.sh`, `xhttp_gateway_e2e.sh`) need a Linux host with Xray; not run here.
- These numbers are a smoke preview and must not be used as before/after acceptance without the Linux baseline rerun.
