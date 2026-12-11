//! Which hosts a sandboxed command may reach: the list's patterns and what counts as a public
//! address. Used by the settings and by the proxy (`netproxy.rs`). An Owl addition.

// The proxy that uses most of this is Unix only; on other systems only the settings do.
#![cfg_attr(not(unix), allow(dead_code))]

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// Whether `host` (already lower case) is covered by one of the patterns.
pub fn listed(host: &str, hosts: &[String]) -> bool {
    hosts.iter().any(|p| match p.strip_prefix("*.") {
        Some(suffix) => host.len() > suffix.len() + 1 && host.ends_with(&format!(".{suffix}")),
        None => p == host,
    })
}

/// A name a host list may hold: letters, digits, `-` and dots, optionally starting `*.`.
pub fn valid_pattern(p: &str) -> bool {
    let name = p.strip_prefix("*.").unwrap_or(p);
    valid_name(name) && !name.is_empty()
}

pub fn valid_name(name: &str) -> bool {
    name.len() <= 253
        && name.contains('.')
        && name.split('.').all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
        // No real top-level name is only digits, so `127.1` and `2130706433.1` are addresses.
        && name.rsplit('.').next().is_some_and(|tld| tld.bytes().any(|b| b.is_ascii_alphabetic()))
}

/// Whether an address is an ordinary one on the internet.
pub fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => public_v4(v4),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => public_v4(v4),
            None => public_v6(v6),
        },
    }
}

fn public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_multicast()
        || a == 0
        || (a == 100 && (64..=127).contains(&b))
        || (a == 192 && b == 0 && c == 0)
        || (a == 192 && b == 0 && c == 2)
        || (a == 198 && (b == 18 || b == 19))
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113)
        || a >= 240)
}

fn public_v6(ip: Ipv6Addr) -> bool {
    let seg = ip.segments();
    !(ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_multicast()
        || (seg[0] & 0xfe00) == 0xfc00 // unique local
        || (seg[0] & 0xffc0) == 0xfe80 // link local
        || (seg[0] == 0x2001 && seg[1] == 0x0db8) // documentation
        || (seg[0] == 0x0064 && seg[1] == 0xff9b) // NAT64: it can hide a private v4 address
        || seg[0] == 0x2002) // 6to4: the same
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns_cover_a_name_or_the_names_under_it() {
        let hosts: Vec<String> = ["github.com", "*.crates.io"].map(String::from).to_vec();
        assert!(listed("github.com", &hosts));
        assert!(listed("static.crates.io", &hosts));
        assert!(listed("a.b.crates.io", &hosts));
        assert!(
            !listed("crates.io", &hosts),
            "the star needs a name in front"
        );
        assert!(!listed("evilcrates.io", &hosts));
        assert!(!listed("github.com.evil.example", &hosts));
        assert!(!listed("api.github.com", &hosts));
        for ok in ["github.com", "*.crates.io", "a-b.example.org"] {
            assert!(valid_pattern(ok), "{ok}");
        }
        for bad in [
            "",
            "*",
            "*.",
            "com",
            "1.2.3.4",
            "a b.com",
            "-a.com",
            "a..com",
            "*.*.com",
            "http://a.com",
        ] {
            assert!(!valid_pattern(bad), "{bad}");
        }
    }

    #[test]
    fn only_ordinary_internet_addresses_pass() {
        for ok in ["93.184.216.34", "1.1.1.1", "2606:4700:4700::1111"] {
            assert!(public(ok.parse().unwrap()), "{ok}");
        }
        for bad in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "224.0.0.1",
            "255.255.255.255",
            "198.18.0.1",
            "::1",
            "::",
            "fe80::1",
            "fc00::1",
            "fd12::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "64:ff9b::7f00:1",
            "2002:7f00:1::1",
        ] {
            assert!(!public(bad.parse().unwrap()), "{bad}");
        }
    }

    #[test]
    fn address_literals_and_look_alikes_are_not_names() {
        for bad in [
            "127.0.0.1",
            "1.2.3.4",
            "0x7f.1",
            "2130706433",
            "localhost",
            "a_b.com",
            "x",
        ] {
            assert!(!valid_name(bad), "{bad}");
        }
        assert!(valid_name("example.com") && valid_name("a-1.b2.example.co.uk"));
    }
}
