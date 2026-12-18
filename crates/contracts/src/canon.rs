//! Canonical forms with exactly one owner, so that two components never disagree on them.
//!
//! | Value | Function | Used by |
//! |---|---|---|
//! | login | [`normalize_login`] | auth, admin, store-auth |
//! | names, titles, labels | [`clean_name`] | every router |
//! | question | [`clean_question`] | api-chat |
//! | model base URL | [`normalize_base_url`] | gateway, netguard |
//! | grant host | [`canonical_host`] | admin, netguard |
//! | random tokens | [`new_token`] | auth, admin, store-jobs (via SQL) |
//! | token at rest | [`token_hash`]: SHA-256 of the token's UTF-8 text | every store, admin, SQL |

use crate::error::{Error, Result};
use sha2::{Digest, Sha256};
use std::net::IpAddr;

/// Lowercase ASCII letters, digits, `.`, `_` and `-`, starting with a letter or digit, 3 to 64
/// characters, after trimming and lowercasing. Admin, invite acceptance and login all use this.
pub fn normalize_login(login: &str) -> Result<String> {
    let login = login.trim().to_ascii_lowercase();
    let ok = (3..=64).contains(&login.len())
        && login.bytes().next().is_some_and(|b| b.is_ascii_alphanumeric())
        && login
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if ok {
        Ok(login)
    } else {
        Err(Error::Invalid(
            "A username is 3 to 64 letters, digits, dots, dashes or underscores.".into(),
        ))
    }
}

fn bad_text(c: char) -> bool {
    (c.is_control() && !matches!(c, '\n' | '\t')) || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// A notebook name, source title or label: trimmed, one line, 1 to `max` characters, no control
/// or bidirectional-override characters.
pub fn clean_name(text: &str, max: usize) -> Result<String> {
    let text = text.trim();
    if text.is_empty() || text.chars().count() > max || text.chars().any(|c| bad_text(c) || c == '\n') {
        return Err(Error::Invalid(format!("Use 1 to {max} characters on one line.")));
    }
    Ok(text.to_owned())
}

/// A question: trimmed, 1 to `limits::MAX_QUESTION_CHARS` characters (Unicode scalar values,
/// which is what the browser must count too), no control characters except newline and tab.
pub fn clean_question(text: &str) -> Result<String> {
    let max = crate::limits::MAX_QUESTION_CHARS;
    let text = text.trim();
    if text.is_empty() || text.chars().count() > max || text.chars().any(bad_text) {
        return Err(Error::Invalid(format!("Ask a question of 1 to {max} characters.")));
    }
    Ok(text.to_owned())
}

/// Lowercase, no trailing dot, no IPv6 brackets, IP addresses in their shortest form. A name is
/// compared as typed, never resolved.
pub fn canonical_host(host: &str) -> String {
    let host = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.');
    match host.parse::<IpAddr>() {
        Ok(ip) => ip.to_canonical().to_string(),
        Err(_) => host.to_ascii_lowercase(),
    }
}

/// A model endpoint's base URL, checked and normalized.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BaseUrl {
    /// `scheme://host[:port]/path`, no trailing slash. Stored and shown.
    pub url: String,
    /// As [`canonical_host`] produces it.
    pub host: String,
    /// Explicit, also when it is the scheme's default.
    pub port: u16,
    pub https: bool,
}

/// Rejects anything but http(s), user info, query, fragment and loopback names. Whether the
/// address may be reached is `netguard`'s decision, at every request.
pub fn normalize_base_url(raw: &str) -> Result<BaseUrl> {
    let invalid = |m: &str| Error::Invalid(m.into());
    let url = url::Url::parse(raw.trim()).map_err(|_| invalid("That isn't a valid URL."))?;
    let https = match url.scheme() {
        "https" => true,
        "http" => false,
        _ => return Err(invalid("The URL must start with http:// or https://.")),
    };
    if !url.username().is_empty() || url.password().is_some() {
        return Err(invalid("Put the key in the key field, not in the URL."));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(invalid(
            "The URL can't have a query or fragment. Put any key in the key field.",
        ));
    }
    let host = canonical_host(url.host_str().ok_or_else(|| invalid("The URL needs a host."))?);
    let loopback = host == "localhost"
        || host.ends_with(".localhost")
        || host
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback() || ip.is_unspecified());
    if loopback {
        return Err(invalid(
            "localhost means the gateway's own container. For a model on this computer use \
             http://host.docker.internal:<port>/v1, which an admin must allow for you.",
        ));
    }
    let port = url
        .port_or_known_default()
        .ok_or_else(|| invalid("The URL needs a port."))?;
    let bracketed = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.clone()
    };
    let shown = match url.port() {
        Some(p) => format!("{bracketed}:{p}"),
        None => bracketed,
    };
    let path = url.path().trim_end_matches('/');
    Ok(BaseUrl {
        url: format!("{}://{shown}{path}", url.scheme()),
        host,
        port,
        https,
    })
}

/// 256 random bits as 64 lowercase hex characters.
pub fn new_token() -> String {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("the operating system has no random source");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// How every token is stored: SHA-256 of its UTF-8 text. SQL: `sha256(convert_to($1, 'UTF8'))`.
pub fn token_hash(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logins() {
        assert_eq!(normalize_login("  Ada.Lovelace ").unwrap(), "ada.lovelace");
        for bad in ["ab", "-ada", "ada lovelace", "ädä", "", &"a".repeat(65)] {
            assert!(normalize_login(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn hosts() {
        for (raw, want) in [
            ("Host.Docker.Internal.", "host.docker.internal"),
            ("[::1]", "::1"),
            ("::0001", "::1"),
            ("10.0.0.1", "10.0.0.1"),
            ("[::ffff:10.0.0.1]", "10.0.0.1"),
        ] {
            assert_eq!(canonical_host(raw), want, "{raw}");
        }
    }

    #[test]
    fn base_urls() {
        let u = normalize_base_url("http://Host.Docker.Internal:11434/v1/").unwrap();
        assert_eq!(
            (u.url.as_str(), u.host.as_str(), u.port, u.https),
            (
                "http://host.docker.internal:11434/v1",
                "host.docker.internal",
                11434,
                false
            )
        );
        let u = normalize_base_url("https://api.example.com/v1").unwrap();
        assert_eq!((u.url.as_str(), u.port), ("https://api.example.com/v1", 443));
        let u = normalize_base_url("http://[fd00::5]:8080/v1").unwrap();
        assert_eq!(
            (u.url.as_str(), u.host.as_str()),
            ("http://[fd00::5]:8080/v1", "fd00::5")
        );
        for bad in [
            "ftp://x.example/v1",
            "https://user:pw@x.example/v1",
            "https://x.example/v1?key=sk",
            "https://x.example/v1#k",
            "http://localhost:11434/v1",
            "http://127.0.0.1:11434/v1",
            "http://[::1]:11434/v1",
            "http://0.0.0.0:11434/v1",
            "not a url",
        ] {
            assert!(normalize_base_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn names_and_questions() {
        assert_eq!(clean_name("  Biology ", 10).unwrap(), "Biology");
        for bad in ["", "   ", "a\nb", "a\u{0}b", "a\u{202e}b", "elevenchars"] {
            assert!(clean_name(bad, 10).is_err(), "{bad:?}");
        }
        assert!(clean_question("What is\nmitosis?").is_ok());
        assert!(clean_question("nul \u{0} here").is_err());
    }

    #[test]
    fn tokens() {
        let (a, b) = (new_token(), new_token());
        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
        assert_eq!(token_hash("abc")[..4], [0xba, 0x78, 0x16, 0xbf]);
    }
}
