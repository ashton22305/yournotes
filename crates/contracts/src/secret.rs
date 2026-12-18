//! Secrets never implement `Serialize` or `Display`, and their `Debug` is redacted.

macro_rules! secrets {
    ($($(#[$doc:meta])* $name:ident),* $(,)?) => {$(
        $(#[$doc])*
        #[derive(Clone, PartialEq, Eq)]
        pub struct $name(String);

        impl<'de> serde::Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                // serde's own type error would quote the value.
                String::deserialize(d)
                    .map(Self)
                    .map_err(|_| serde::de::Error::custom(concat!(stringify!($name), " must be a string")))
            }
        }

        impl $name {
            pub fn new(value: impl Into<String>) -> Self {
                Self(value.into())
            }

            /// 256 random bits (`canon::new_token`).
            pub fn generate() -> Self {
                Self(crate::canon::new_token())
            }

            /// What the database stores (`canon::token_hash`).
            pub fn hash(&self) -> [u8; 32] {
                crate::canon::token_hash(&self.0)
            }

            /// Call only where the value is sent, hashed, encrypted or bound as a query parameter.
            pub fn expose(&self) -> &str {
                &self.0
            }
        }

        impl std::fmt::Debug for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(concat!(stringify!($name), "([redacted])"))
            }
        }
    )*};
}

secrets! {
    /// Raw browser session token. The database stores its SHA-256.
    SessionToken,
    /// Raw job lease token. The database stores its SHA-256.
    LeaseToken,
    InviteToken,
    /// One-time password reset, issued by the admin CLI, carried in the link's URL fragment.
    ResetToken,
    Password,
    ApiKey,
}

/// Who is asking. The database derives the user from it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Credential {
    Session(SessionToken),
    Lease(LeaseToken),
}

/// Who is calling a model. A job cannot name an endpoint: its lease determines it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelCaller {
    Session {
        token: SessionToken,
        endpoint_id: crate::ids::EndpointId,
    },
    Job {
        lease: LeaseToken,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_is_redacted() {
        let s = "hunter2";
        let printed = format!(
            "{:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?}",
            ModelCaller::Job {
                lease: LeaseToken::new(s)
            },
            ModelCaller::Session {
                token: SessionToken::new(s),
                endpoint_id: crate::ids::EndpointId::new()
            },
            Credential::Session(SessionToken::new(s)),
            InviteToken::new(s),
            ResetToken::new(s),
            Password::new(s),
            ApiKey::new(s),
            Credential::Lease(LeaseToken::new(s)),
        );
        assert!(!printed.contains(s), "{printed}");
    }

    #[test]
    fn decode_errors_do_not_echo() {
        let err = serde_json::from_str::<Password>("31337424242").unwrap_err().to_string();
        assert!(!err.contains("31337"), "{err}");
        assert_eq!(serde_json::from_str::<ApiKey>("\"sk\"").unwrap().expose(), "sk");
    }
}
