//! Validation for client addresses supplied by the trusted edge.

use std::net::{IpAddr, Ipv4Addr};

/// Returns true when `ip` is acceptable as a public client address.
///
/// Rejects loopback, unspecified, multicast, broadcast, private, link-local,
/// carrier-grade NAT, and IPv4-mapped forms of those addresses.
pub fn is_public_client_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => is_public_v4(ip),
        IpAddr::V6(ip) => {
            if ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_multicast()
                || ip.is_unique_local()
                || ip.is_unicast_link_local()
            {
                return false;
            }
            match ip.to_ipv4() {
                Some(ip) => is_public_v4(ip),
                None => true,
            }
        }
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    !(ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || ip.is_broadcast()
        || ip.is_private()
        || ip.is_link_local()
        || is_shared_v4(ip))
}

fn is_shared_v4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    octets[0] == 100 && (octets[1] & 0xc0) == 64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(value: &str) -> IpAddr {
        value.parse().unwrap()
    }

    #[test]
    fn accepts_public_addresses() {
        assert!(is_public_client_ip(ip("203.0.113.10")));
        assert!(is_public_client_ip(ip("198.51.100.9")));
        assert!(is_public_client_ip(ip("2001:db8::1")));
        assert!(is_public_client_ip(ip("2001:4860:4860::8888")));
        assert!(is_public_client_ip(ip("::ffff:203.0.113.10")));
    }

    #[test]
    fn rejects_local_and_special_addresses() {
        for value in [
            "127.0.0.1",
            "127.255.255.254",
            "10.0.0.1",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.1.1",
            "100.64.0.1",
            "100.127.255.254",
            "0.0.0.0",
            "255.255.255.255",
            "224.0.0.1",
            "::1",
            "::",
            "fe80::1",
            "fd00::1",
            "ff02::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
        ] {
            assert!(!is_public_client_ip(ip(value)), "{value}");
        }
    }
}
