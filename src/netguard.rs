//! Where a model URL may point (DESIGN 8). Checked on every request against every address the
//! name resolves to, and the connection goes to a checked address.

use crate::error::{Dependency, Error, Result};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use url::Url;

#[derive(Clone, Copy)]
pub struct Range {
    addr: IpAddr,
    bits: u32,
}

impl Range {
    pub fn parse(text: &str) -> Option<Self> {
        let (addr, bits) = text.split_once('/')?;
        let addr: IpAddr = addr.parse().ok()?;
        let bits: u32 = bits.parse().ok()?;
        (bits <= if addr.is_ipv4() { 32 } else { 128 }).then_some(Self { addr, bits })
    }

    fn contains(&self, ip: IpAddr) -> bool {
        match (self.addr, ip) {
            (IpAddr::V4(a), IpAddr::V4(b)) => {
                let shift = 32 - self.bits;
                u32::from(a).checked_shr(shift).unwrap_or(0) == u32::from(b).checked_shr(shift).unwrap_or(0)
            }
            (IpAddr::V6(a), IpAddr::V6(b)) => {
                let shift = 128 - self.bits;
                u128::from(a).checked_shr(shift).unwrap_or(0) == u128::from(b).checked_shr(shift).unwrap_or(0)
            }
            _ => false,
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Class {
    Public,
    /// Only with an operator's grant.
    Private,
    Never,
}

pub fn classify(ip: IpAddr, blocked: &[Range]) -> Class {
    let ip = ip.to_canonical();
    // Cloud metadata and platform addresses, and anything not a real destination.
    let metadata = [
        IpAddr::V4(Ipv4Addr::new(168, 63, 129, 16)),
        IpAddr::V4(Ipv4Addr::new(100, 100, 100, 200)),
        IpAddr::V6(Ipv6Addr::new(0xfd00, 0xec2, 0, 0, 0, 0, 0, 0x254)),
    ];
    if metadata.contains(&ip) || blocked.iter().any(|r| r.contains(ip)) || ip.is_unspecified() || ip.is_multicast() {
        return Class::Never;
    }
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, c, _] = v4.octets();
            if v4.is_link_local() || v4.is_broadcast() || a == 0 || a >= 240 {
                Class::Never
            } else if v4.is_loopback()
                || v4.is_private()
                || (a == 100 && (64..128).contains(&b))
                || (a == 192 && b == 0 && c == 0)
                || (a == 198 && (b == 18 || b == 19))
                || v4.is_documentation()
            {
                Class::Private
            } else {
                Class::Public
            }
        }
        IpAddr::V6(v6) => {
            let first = v6.segments()[0];
            if (first & 0xffc0) == 0xfe80 {
                Class::Never
            } else if v6.is_loopback() || (first & 0xfe00) == 0xfc00 {
                Class::Private
            } else if (first & 0xe000) != 0x2000 || first == 0x2002 {
                // Translation and reserved blocks can embed private addresses.
                Class::Never
            } else {
                Class::Public
            }
        }
    }
}

/// `scheme://host[:port]/path` with no trailing slash, user info, query or fragment.
pub fn normalize(raw: &str) -> Result<(String, Url)> {
    let bad = |m: &str| Error::invalid(m);
    let url = Url::parse(raw.trim()).map_err(|_| bad("That isn't a valid URL."))?;
    let plain = matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none();
    if !plain {
        return Err(bad("Use an http or https URL with nothing after the path."));
    }
    let text = url.as_str().trim_end_matches('/').to_owned();
    Ok((text, url))
}

pub fn host_of(url: &Url) -> String {
    url.host_str()
        .unwrap_or_default()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

/// An HTTP client that can only reach the checked address for this URL. `granted` says whether an
/// operator allowed this host and port as a private destination.
pub async fn client(url: &Url, granted: bool, blocked: &[Range]) -> Result<reqwest::Client> {
    let host = host_of(url);
    let port = url.port_or_known_default().unwrap_or(443);
    let addresses: Vec<SocketAddr> = match host.parse::<IpAddr>() {
        Ok(ip) => vec![SocketAddr::new(ip, port)],
        Err(_) => tokio::net::lookup_host((host.as_str(), port))
            .await
            .map_err(|_| Error::unavailable(Dependency::ChatModel))?
            .collect(),
    };
    if addresses.is_empty() {
        return Err(Error::unavailable(Dependency::ChatModel));
    }
    let not_allowed =
        || Error::forbidden("That address isn't allowed. A private address needs your admin's permission.");
    for address in &addresses {
        match classify(address.ip(), blocked) {
            Class::Never => return Err(not_allowed()),
            Class::Private if !granted => return Err(not_allowed()),
            Class::Public if url.scheme() != "https" && !granted => {
                return Err(Error::forbidden("Use https for a model on the internet."));
            }
            _ => {}
        }
    }
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .resolve_to_addrs(url.host_str().unwrap_or_default(), &addresses)
        .build()
        .map_err(Error::internal)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_addresses() {
        let blocked = [Range::parse("172.30.0.0/16").unwrap()];
        let class = |ip: &str| classify(ip.parse().unwrap(), &blocked);
        for ip in ["8.8.8.8", "2606:4700::1111"] {
            assert_eq!(class(ip), Class::Public, "{ip}");
        }
        for ip in
            ["127.0.0.1", "10.1.2.3", "172.17.0.1", "192.168.1.1", "100.64.0.1", "::1", "fd12::1", "::ffff:10.0.0.1"]
        {
            assert_eq!(class(ip), Class::Private, "{ip}");
        }
        for ip in [
            "169.254.169.254",
            "::ffff:169.254.169.254",
            "168.63.129.16",
            "172.30.0.5",
            "0.0.0.0",
            "fe80::1",
            "64:ff9b::a9fe:a9fe",
            "2002:a9fe:a9fe::1",
            "fd00:ec2::254",
            "224.0.0.1",
        ] {
            assert_eq!(class(ip), Class::Never, "{ip}");
        }
    }

    #[tokio::test]
    async fn private_needs_a_grant_and_public_needs_https() {
        let url = |s: &str| normalize(s).unwrap().1;
        assert!(client(&url("http://127.0.0.1:11434/v1"), false, &[]).await.is_err());
        assert!(client(&url("http://127.0.0.1:11434/v1"), true, &[]).await.is_ok());
        assert!(client(&url("http://8.8.8.8/v1"), false, &[]).await.is_err());
        assert!(client(&url("https://8.8.8.8/v1"), false, &[]).await.is_ok());
        assert!(client(&url("http://169.254.169.254/"), true, &[]).await.is_err());
        // Other spellings of loopback are still loopback.
        assert!(client(&url("http://2130706433/"), false, &[]).await.is_err());
        assert!(normalize("https://user:pw@example.com").is_err());
        assert!(normalize("file:///etc/passwd").is_err());
    }
}
