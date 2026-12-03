//! Small network helpers shared by the listener, bridge and gateway.

use std::time::Duration;

use socket2::{SockRef, TcpKeepalive};

/// Probe interval/retry defaults recommended by the 2026-12-04 plan.
pub const TCP_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);
pub const TCP_KEEPALIVE_RETRIES: u32 = 4;

/// Enable TCP keepalive with a 60 s idle default on an accepted connection.
///
/// Some platforms reject the per-socket interval/retry knobs (macOS), so a
/// failure falls back to plain `SO_KEEPALIVE` and returns the first error for
/// the caller to log at debug level.
pub fn apply_tcp_keepalive(stream: &tokio::net::TcpStream, idle: Duration) -> std::io::Result<()> {
    let socket = SockRef::from(stream);
    let keepalive = TcpKeepalive::new()
        .with_time(idle)
        .with_interval(TCP_KEEPALIVE_INTERVAL)
        .with_retries(TCP_KEEPALIVE_RETRIES);
    if let Err(error) = socket.set_tcp_keepalive(&keepalive) {
        socket.set_keepalive(true)?;
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::{TcpListener, TcpStream};

    #[tokio::test]
    async fn tcp_keepalive_is_enabled_on_accepted_stream() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let client = tokio::spawn(async move { TcpStream::connect(addr).await.unwrap() });
        let (server, _) = listener.accept().await.unwrap();
        let _client = client.await.unwrap();
        apply_tcp_keepalive(&server, Duration::from_secs(60)).unwrap();
        let socket = SockRef::from(&server);
        assert!(socket.keepalive().unwrap());
    }
}
