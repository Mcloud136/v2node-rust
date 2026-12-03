//! C0e / L3 整机基准：本机 TCP 回环 + 完整 VLESS Encryption 泵。
//!
//! 口径见 `docs/benchmark-spec.md` L3：本机回环、真实 socket、无公网 IO。
//! 运行：`cargo run --release --example bench_l3_loopback`
//!
//! 与 L2（`DuplexStream` 内存流）对比，量化系统调用 / TCP 栈边界开销。
//! 范围说明：本层未接 mock 面板 / 订阅，只覆盖数据面；RSS 采样需平台 API，
//! 列为剩余缺口，见正式开发前测试报告。

use anyhow::{Context, Result};
use base64::Engine;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    runtime::Builder,
};
use v2node_proto::encryption::{ClientEncryptionConfig, EncryptionServer, client_handshake};
use x25519_dalek::{PublicKey, StaticSecret};

const PAYLOAD_BYTES: usize = 1 << 20;
const DEFAULT_ROUNDS: usize = 5;
const TIMEOUT: Duration = Duration::from_secs(60);
const QUICK_LADDER: [usize; 3] = [1, 8, 32];
/// Production-scale ladder required by docs/benchmark-spec.md W10.
const FULL_LADDER: [usize; 4] = [1, 40, 200, 1000];

type ServerCfg = Arc<EncryptionServer>;
type ClientCfg = Arc<ClientEncryptionConfig>;

fn config_pair() -> Result<(ServerCfg, ClientCfg)> {
    let secret_bytes = [7u8; 32];
    let secret = StaticSecret::from(secret_bytes);
    let public = PublicKey::from(&secret);
    let encoder = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let decryption = format!(
        "mlkem768x25519plus.native.600s.{}",
        encoder.encode(secret_bytes)
    );
    let encryption = format!(
        "mlkem768x25519plus.native.0rtt.{}",
        encoder.encode(public.to_bytes())
    );
    let server = EncryptionServer::from_decryption(&decryption)
        .context("parse decryption")?
        .context("server config must be present")?;
    let client = ClientEncryptionConfig::parse(&encryption).context("parse encryption")?;
    Ok((server, Arc::new(client)))
}

async fn tcp_pair() -> Result<(TcpStream, TcpStream)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let task = tokio::spawn(async move {
        let (stream, _) = listener.accept().await?;
        Ok::<TcpStream, std::io::Error>(stream)
    });
    let client = TcpStream::connect(addr).await?;
    let server = task.await??;
    Ok((client, server))
}

async fn handshake_over_tcp(server: ServerCfg, client: ClientCfg) -> Result<Duration> {
    let (client_io, server_io) = tcp_pair().await?;
    let task = tokio::spawn(async move { server.handshake(server_io).await });
    let start = Instant::now();
    let (client_app, client_pump) = client_handshake(client_io, client.as_ref()).await?;
    let (server_app, server_pump) = task.await??;
    let elapsed = start.elapsed();
    drop(client_app);
    drop(server_app);
    client_pump.abort();
    server_pump.abort();
    Ok(elapsed)
}

async fn transfer_over_tcp(
    server: ServerCfg,
    client: ClientCfg,
    payload: Arc<Vec<u8>>,
) -> Result<Duration> {
    let (client_io, server_io) = tcp_pair().await?;
    let task = tokio::spawn(async move { server.handshake(server_io).await });
    let (client_app, client_pump) = client_handshake(client_io, client.as_ref()).await?;
    let (server_app, server_pump) = task.await??;
    let (_client_reader, mut client_writer) = tokio::io::split(client_app);
    let (mut server_reader, _server_writer) = tokio::io::split(server_app);
    let mut received = vec![0u8; payload.len()];
    let start = Instant::now();
    let (written, read) = tokio::join!(
        client_writer.write_all(payload.as_slice()),
        server_reader.read_exact(&mut received)
    );
    written.context("client write")?;
    read.context("server read")?;
    let elapsed = start.elapsed();
    client_pump.abort();
    server_pump.abort();
    Ok(elapsed)
}

fn percentile(values: &mut [f64], fraction: f64) -> f64 {
    values.sort_by(f64::total_cmp);
    if values.is_empty() {
        return 0.0;
    }
    let index = ((values.len() - 1) as f64 * fraction).ceil() as usize;
    values[index.min(values.len() - 1)]
}

fn measure_single(
    rounds: usize,
    server: &ServerCfg,
    client: &ClientCfg,
    payload: &Arc<Vec<u8>>,
) -> Result<(f64, f64, f64, f64)> {
    let rt = Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()?;
    let mut handshake_us = Vec::with_capacity(rounds);
    let mut transfer_s = Vec::with_capacity(rounds);
    for _ in 0..rounds {
        let hs = rt.block_on(async {
            tokio::time::timeout(
                TIMEOUT,
                handshake_over_tcp(Arc::clone(server), Arc::clone(client)),
            )
            .await
        })??;
        handshake_us.push(hs.as_secs_f64() * 1e6);
        let d = rt.block_on(async {
            tokio::time::timeout(
                TIMEOUT,
                transfer_over_tcp(Arc::clone(server), Arc::clone(client), Arc::clone(payload)),
            )
            .await
        })??;
        transfer_s.push(d.as_secs_f64());
    }
    Ok((
        percentile(&mut handshake_us, 0.5),
        percentile(&mut handshake_us, 0.99),
        percentile(&mut transfer_s, 0.5),
        percentile(&mut transfer_s, 0.99),
    ))
}

fn measure_ladder(
    concurrency: usize,
    rounds: usize,
    server: &ServerCfg,
    client: &ClientCfg,
    payload: &Arc<Vec<u8>>,
) -> Result<Vec<f64>> {
    let rt = Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()?;
    let mut samples = Vec::with_capacity(rounds);
    for _ in 0..rounds {
        let elapsed = rt.block_on(async {
            tokio::time::timeout(TIMEOUT, async {
                let start = Instant::now();
                let mut handles = Vec::with_capacity(concurrency);
                for _ in 0..concurrency {
                    handles.push(tokio::spawn(transfer_over_tcp(
                        Arc::clone(server),
                        Arc::clone(client),
                        Arc::clone(payload),
                    )));
                }
                for handle in handles {
                    handle.await??;
                }
                Ok::<Duration, anyhow::Error>(start.elapsed())
            })
            .await
            .context("ladder round timed out")?
        })?;
        samples.push(elapsed.as_secs_f64());
    }
    Ok(samples)
}

struct Args {
    ladder: Vec<usize>,
    rounds: usize,
    full: bool,
}

fn parse_args() -> Args {
    let mut ladder: Option<Vec<usize>> = None;
    let mut rounds: Option<usize> = None;
    let mut full = false;
    let mut iter = std::env::args().skip(1);
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--full" => full = true,
            "--rounds" => {
                rounds = iter.next().and_then(|value| value.parse().ok());
            }
            "--ladder" => {
                ladder = iter.next().map(|value| {
                    value
                        .split(',')
                        .filter_map(|item| item.trim().parse::<usize>().ok())
                        .filter(|item| *item > 0)
                        .collect()
                });
            }
            other => {
                eprintln!("unknown argument {other}");
                eprintln!(
                    "usage: bench_l3_loopback [--full] [--ladder 1,40,200,1000] [--rounds N]"
                );
                std::process::exit(2);
            }
        }
    }
    let ladder = ladder.unwrap_or_else(|| {
        if full {
            FULL_LADDER.to_vec()
        } else {
            QUICK_LADDER.to_vec()
        }
    });
    Args {
        ladder,
        rounds: rounds.unwrap_or(DEFAULT_ROUNDS).max(1),
        full,
    }
}

/// Resident set size from /proc (Linux acceptance host only; `None` elsewhere).
fn rss_mib() -> Option<f64> {
    #[cfg(target_os = "linux")]
    {
        let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
        let pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
        // Linux user-space page size for the supported targets (x86_64/aarch64).
        Some(pages as f64 * 4.0 / 1024.0)
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

fn git_commit() -> String {
    std::process::Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .unwrap_or_else(|| "unknown".to_owned())
}

fn utc_date() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let days = (secs / 86_400) as i64;
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    format!("{year:04}-{month:02}-{day:02}")
}

/// Environment fields required by docs/benchmark-spec.md section 6.
struct BenchEnv {
    cpu: String,
    os: String,
    command: String,
}

fn cpu_model() -> String {
    #[cfg(target_os = "linux")]
    {
        if let Ok(text) = std::fs::read_to_string("/proc/cpuinfo")
            && let Some(line) = text.lines().find(|line| line.starts_with("model name"))
            && let Some(value) = line.split(':').nth(1)
        {
            return value.trim().to_owned();
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(value) = std::env::var("PROCESSOR_IDENTIFIER") {
            return value;
        }
    }
    std::env::consts::ARCH.to_owned()
}

fn bench_environment() -> BenchEnv {
    BenchEnv {
        cpu: cpu_model(),
        os: format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
        command: std::env::args().collect::<Vec<_>>().join(" "),
    }
}

#[allow(clippy::too_many_arguments)]
fn print_row(
    env: &BenchEnv,
    date: &str,
    commit: &str,
    workload: &str,
    metric: &str,
    unit: &str,
    p50: f64,
    p99: f64,
    samples: usize,
    notes: &str,
) {
    let command = env.command.replace('"', "'");
    let cpu = env.cpu.replace('"', "'");
    println!(
        "date={date},commit={commit},language=rust,compiler=rustc,workload={workload},layer=L3,metric={metric},unit={unit},p50={p50:.3},p99={p99:.3},samples={samples},cpu=\"{cpu}\",os={},command=\"{command}\",notes=\"{notes}\"",
        env.os
    );
}

fn main() -> Result<()> {
    let args = parse_args();
    let (server, client) = config_pair()?;
    let payload = Arc::new(vec![0xABu8; PAYLOAD_BYTES]);
    let date = utc_date();
    let commit = git_commit();
    let env = bench_environment();

    println!("C0e / L3 loopback benchmark - 127.0.0.1 TCP, no public network IO");
    println!(
        "payload={} MiB  rounds={}  ladder={:?}  full={}  rss_mib={:?}",
        PAYLOAD_BYTES >> 20,
        args.rounds,
        args.ladder,
        args.full,
        rss_mib()
    );
    println!("{}", "-".repeat(84));

    let (hs_p50, hs_p99, single_p50, single_p99) =
        measure_single(args.rounds, &server, &client, &payload)?;
    println!("W11 connect + handshake  p50 {hs_p50:>10.1} us   p99 {hs_p99:>10.1} us");
    println!(
        "W12 1 MiB single session p50 {:>10.2} ms   p99 {:>10.2} ms   throughput p50 {:>8.1} MiB/s",
        single_p50 * 1e3,
        single_p99 * 1e3,
        1.0 / single_p50
    );
    print_row(
        &env,
        &date,
        &commit,
        "W11",
        "connect_handshake",
        "us",
        hs_p50,
        hs_p99,
        args.rounds,
        "loopback tcp, 4 workers",
    );
    print_row(
        &env,
        &date,
        &commit,
        "W12",
        "single_session_transfer",
        "ms",
        single_p50 * 1e3,
        single_p99 * 1e3,
        args.rounds,
        "1 MiB payload, loopback tcp",
    );

    println!("{}", "-".repeat(84));
    println!(
        "W13 connection ladder (4 workers, {}-round samples)",
        args.rounds
    );
    for concurrency in &args.ladder {
        let mut samples = measure_ladder(*concurrency, args.rounds, &server, &client, &payload)?;
        let p50 = percentile(&mut samples, 0.5);
        let p99 = percentile(&mut samples, 0.99);
        println!(
            "  {concurrency:>4} sessions  p50 {:>8.2} ms  p99 {:>8.2} ms  throughput p50 {:>8.1} MiB/s",
            p50 * 1e3,
            p99 * 1e3,
            *concurrency as f64 / p50
        );
        print_row(
            &env,
            &date,
            &commit,
            "W13",
            &format!("ladder_{concurrency}_completion"),
            "ms",
            p50 * 1e3,
            p99 * 1e3,
            args.rounds,
            &format!("workers=4,sessions={concurrency},payload_mib=1"),
        );
    }
    if let Some(rss) = rss_mib() {
        println!("rss_mib={rss:.1}");
    }
    Ok(())
}
