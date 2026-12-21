//! Model keys at rest: XChaCha20-Poly1305 under a versioned master key only the gateway has. The
//! associated data ties a ciphertext to its owner, endpoint and URL.

use crate::error::{Error, Result};
use base64::{Engine, engine::general_purpose::STANDARD};
use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, Payload},
};
use std::collections::BTreeMap;
use uuid::Uuid;

/// What a model key's ciphertext is tied to: its owner, or the shared model, its row and its URL.
pub fn model_key_binding(owner: Option<Uuid>, id: Uuid, base_url: &str) -> String {
    let owner = owner.map_or("shared".to_owned(), |o| o.to_string());
    format!("{owner}|{id}|{base_url}")
}

pub struct Vault {
    keys: BTreeMap<i32, XChaCha20Poly1305>,
}

impl Vault {
    /// `1:<base64 of 32 bytes>`, several separated by commas. The highest version encrypts.
    pub fn parse(text: &str) -> Result<Self> {
        let bad = || Error::internal("GATEWAY_KEYS must be version:base64-32-bytes");
        let mut keys = BTreeMap::new();
        for entry in text.split(',') {
            let (version, key) = entry.trim().split_once(':').ok_or_else(bad)?;
            let bytes = STANDARD.decode(key).map_err(|_| bad())?;
            let cipher = XChaCha20Poly1305::new_from_slice(&bytes).map_err(|_| bad())?;
            keys.insert(version.parse().map_err(|_| bad())?, cipher);
        }
        Ok(Self { keys })
    }

    pub fn encrypt(&self, secret: &str, bound_to: &str) -> Result<(Vec<u8>, i32)> {
        let (version, cipher) = self.keys.last_key_value().ok_or_else(|| Error::internal("no master key"))?;
        let mut nonce = [0u8; 24];
        getrandom::fill(&mut nonce).map_err(Error::internal)?;
        let sealed = cipher
            .encrypt(&XNonce::from(nonce), Payload { msg: secret.as_bytes(), aad: bound_to.as_bytes() })
            .map_err(|_| Error::internal("encryption failed"))?;
        let mut out = nonce.to_vec();
        out.extend(sealed);
        Ok((out, *version))
    }

    pub fn decrypt(&self, stored: &[u8], version: i32, bound_to: &str) -> Result<String> {
        let failed = || Error::internal("a stored model key could not be decrypted");
        let cipher = self.keys.get(&version).ok_or_else(failed)?;
        let (nonce, sealed) = stored.split_at_checked(24).ok_or_else(failed)?;
        let nonce: [u8; 24] = nonce.try_into().map_err(|_| failed())?;
        let plain = cipher
            .decrypt(&XNonce::from(nonce), Payload { msg: sealed, aad: bound_to.as_bytes() })
            .map_err(|_| failed())?;
        String::from_utf8(plain).map_err(|_| failed())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bound_to_owner_and_url() {
        let vault = Vault::parse(&format!("1:{}", STANDARD.encode([7u8; 32]))).unwrap();
        let (sealed, version) = vault.encrypt("sk-secret", "a|e|https://x").unwrap();
        assert_eq!(vault.decrypt(&sealed, version, "a|e|https://x").unwrap(), "sk-secret");
        assert!(vault.decrypt(&sealed, version, "b|e|https://x").is_err());
        assert!(vault.decrypt(&sealed, version, "a|e|https://y").is_err());
    }
}

#[cfg(test)]
mod failures {
    use super::*;

    fn key(byte: u8) -> String {
        STANDARD.encode([byte; 32])
    }

    #[test]
    fn keys_that_are_not_version_colon_32_bytes_are_refused() {
        for text in
            ["", "no-colon", "1:not base64!", &format!("1:{}", STANDARD.encode([1u8; 5])), &format!("x:{}", key(1))]
        {
            assert!(Vault::parse(text).is_err(), "{text}");
        }
    }

    #[test]
    fn the_newest_key_encrypts_and_older_ones_still_decrypt() {
        let old = Vault::parse(&format!("1:{}", key(1))).unwrap();
        let both = Vault::parse(&format!("1:{}, 2:{}", key(1), key(2))).unwrap();
        let (sealed_old, v1) = old.encrypt("sk", "a").unwrap();
        let (sealed_new, v2) = both.encrypt("sk", "a").unwrap();
        assert_eq!((v1, v2), (1, 2));
        assert_eq!(both.decrypt(&sealed_old, 1, "a").unwrap(), "sk");
        assert!(old.decrypt(&sealed_new, 2, "a").is_err());
    }

    #[test]
    fn without_a_key_nothing_is_sealed_and_damaged_data_is_refused() {
        let empty = Vault { keys: BTreeMap::new() };
        assert!(empty.encrypt("sk", "a").is_err());
        let vault = Vault::parse(&format!("1:{}", key(1))).unwrap();
        let (mut sealed, version) = vault.encrypt("sk", "a").unwrap();
        assert!(vault.decrypt(&sealed, 9, "a").is_err(), "an unknown key version");
        assert!(vault.decrypt(&sealed[..10], version, "a").is_err(), "shorter than a nonce");
        let last = sealed.len() - 1;
        sealed[last] ^= 1;
        assert!(vault.decrypt(&sealed, version, "a").is_err(), "altered");
    }
}
