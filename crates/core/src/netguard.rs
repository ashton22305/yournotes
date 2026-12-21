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

/// Cloud metadata and platform addresses, and anything not a real destination.
fn never_a_destination(ip: IpAddr, blocked: &[Range]) -> bool {
    let metadata = [
        IpAddr::V4(Ipv4Addr::new(168, 63, 129, 16)),
        IpAddr::V4(Ipv4Addr::new(100, 100, 100, 200)),
        IpAddr::V6(Ipv6Addr::new(0xfd00, 0xec2, 0, 0, 0, 0, 0, 0x254)),
    ];
    metadata.contains(&ip) || blocked.iter().any(|r| r.contains(ip)) || ip.is_unspecified() || ip.is_multicast()
}

fn classify_v4(v4: Ipv4Addr) -> Class {
    let [a, b, c, _] = v4.octets();
    let shared_or_reserved =
        (a == 100 && (64..128).contains(&b)) || (a == 192 && b == 0 && c == 0) || (a == 198 && (b == 18 || b == 19));
    if v4.is_link_local() || v4.is_broadcast() || a == 0 || a >= 240 {
        Class::Never
    } else if v4.is_loopback() || v4.is_private() || shared_or_reserved || v4.is_documentation() {
        Class::Private
    } else {
        Class::Public
    }
}

fn classify_v6(v6: Ipv6Addr) -> Class {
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

pub fn classify(ip: IpAddr, blocked: &[Range]) -> Class {
    let ip = ip.to_canonical();
    if never_a_destination(ip, blocked) {
        return Class::Never;
    }
    match ip {
        IpAddr::V4(v4) => classify_v4(v4),
        IpAddr::V6(v6) => classify_v6(v6),
    }
}

fn is_plain(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
}

/// `scheme://host[:port]/path` with no trailing slash, user info, query or fragment.
pub fn normalize(raw: &str) -> Result<(String, Url)> {
    let bad = |m: &str| Error::invalid(m);
    let url = Url::parse(raw.trim()).map_err(|_| bad("That isn't a valid URL."))?;
    if !is_plain(&url) {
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

/// The address of a page or file on the web, as a link keeps it. A query is part of it; the part
/// after `#` is not sent to a server, so it is dropped.
pub fn page_url(raw: &str) -> Result<Url> {
    let bad = || Error::invalid("Use a web address that starts with https:// or http://.");
    let mut url = Url::parse(raw.trim()).map_err(|_| bad())?;
    let signed_in = !url.username().is_empty() || url.password().is_some();
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() || signed_in {
        return Err(bad());
    }
    url.set_fragment(None);
    Ok(url)
}

/// Where the URL's host is, asked once.
async fn resolve(url: &Url) -> Result<Vec<SocketAddr>> {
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
    Ok(addresses)
}

/// Refuses an address that may not be called: never, private without a grant, or plain http on the internet.
fn allowed(address: SocketAddr, https: bool, granted: bool, blocked: &[Range]) -> Result<()> {
    let not_allowed =
        || Error::forbidden("That address isn't allowed. A private address needs your admin's permission.");
    match classify(address.ip(), blocked) {
        Class::Never => Err(not_allowed()),
        Class::Private if !granted => Err(not_allowed()),
        Class::Public if !https && !granted => Err(Error::forbidden("Use https for a model on the internet.")),
        _ => Ok(()),
    }
}

/// An HTTP client that can only reach the checked address for this URL. `granted` says whether an
/// operator allowed this host and port as a private destination.
pub async fn client(url: &Url, granted: bool, blocked: &[Range]) -> Result<reqwest::Client> {
    pinned(url, url.scheme() == "https", granted, blocked).await
}

/// The same for fetching a link. Nothing secret is sent, so a public page may be plain http.
pub async fn page_client(url: &Url, granted: bool, blocked: &[Range]) -> Result<reqwest::Client> {
    pinned(url, true, granted, blocked).await
}

async fn pinned(url: &Url, private_enough: bool, granted: bool, blocked: &[Range]) -> Result<reqwest::Client> {
    let addresses = resolve(url).await?;
    for address in &addresses {
        allowed(*address, private_enough, granted, blocked)?;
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

    fn class(ip: &str) -> Class {
        classify(ip.parse().unwrap(), &[Range::parse("172.30.0.0/16").unwrap()])
    }

    #[test]
    fn public_addresses_are_public() {
        for ip in ["8.8.8.8", "2606:4700::1111"] {
            assert_eq!(class(ip), Class::Public, "{ip}");
        }
    }

    #[test]
    fn private_addresses_need_a_grant() {
        let private = ["127.0.0.1", "10.1.2.3", "172.17.0.1", "192.168.1.1", "100.64.0.1", "::1", "fd12::1"];
        for ip in private.into_iter().chain(["::ffff:10.0.0.1"]) {
            assert_eq!(class(ip), Class::Private, "{ip}");
        }
    }

    #[test]
    fn metadata_blocked_and_reserved_addresses_are_never_reached() {
        let never = ["169.254.169.254", "::ffff:169.254.169.254", "168.63.129.16", "172.30.0.5", "0.0.0.0", "fe80::1"];
        for ip in never.into_iter().chain(["64:ff9b::a9fe:a9fe", "2002:a9fe:a9fe::1", "fd00:ec2::254", "224.0.0.1"]) {
            assert_eq!(class(ip), Class::Never, "{ip}");
        }
    }

    fn url(s: &str) -> Url {
        normalize(s).unwrap().1
    }

    #[tokio::test]
    async fn private_needs_a_grant_and_public_needs_https() {
        assert!(client(&url("http://127.0.0.1:11434/v1"), false, &[]).await.is_err());
        assert!(client(&url("http://127.0.0.1:11434/v1"), true, &[]).await.is_ok());
        assert!(client(&url("http://8.8.8.8/v1"), false, &[]).await.is_err());
        assert!(client(&url("https://8.8.8.8/v1"), false, &[]).await.is_ok());
    }

    #[test]
    fn a_link_keeps_its_query_and_drops_its_fragment() {
        assert_eq!(page_url(" https://x.example/a?b=1#c ").unwrap().as_str(), "https://x.example/a?b=1");
        assert_eq!(page_url("http://x.example").unwrap().as_str(), "http://x.example/");
        for bad in [
            "ftp://x.example/",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "https://u@x.example/",
            "https://:p@x.example/",
            "x.example",
        ] {
            assert!(page_url(bad).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn a_page_may_be_plain_http_but_not_private() {
        assert!(page_client(&url("http://8.8.8.8/"), false, &[]).await.is_ok());
        assert!(page_client(&url("http://127.0.0.1/"), false, &[]).await.is_err());
        assert!(page_client(&url("http://127.0.0.1/"), true, &[]).await.is_ok());
        assert!(page_client(&url("http://169.254.169.254/"), true, &[]).await.is_err());
    }

    #[tokio::test]
    async fn a_grant_never_opens_the_metadata_address_and_other_spellings_of_loopback_are_loopback() {
        assert!(client(&url("http://169.254.169.254/"), true, &[]).await.is_err());
        assert!(client(&url("http://2130706433/"), false, &[]).await.is_err());
        assert!(normalize("https://user:pw@example.com").is_err());
        assert!(normalize("file:///etc/passwd").is_err());
    }
}

#[cfg(test)]
mod addresses {
    use super::*;

    #[test]
    fn an_address_must_be_a_url_that_is_plain() {
        assert_eq!(normalize("not a url").unwrap_err().code, crate::error::Code::Invalid);
        assert_eq!(normalize("https://x.example/v1/?q=1").unwrap_err().code, crate::error::Code::Invalid);
        assert_eq!(normalize(" https://x.example/v1/ ").unwrap().0, "https://x.example/v1");
    }

    #[tokio::test]
    async fn a_name_that_does_not_exist_is_unavailable() {
        let url = Url::parse("https://nothing.invalid/").unwrap();
        assert_eq!(resolve(&url).await.unwrap_err().code, crate::error::Code::Unavailable);
    }
}
