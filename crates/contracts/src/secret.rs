//! Secrets never implement `Serialize` or `Display`, and their `Debug` is redacted.

macro_rules! secrets {
    ($($(#[$doc:meta])* $name:ident),* $(,)?) => {$(
        $(#[$doc])*
        #[derive(Clone, PartialEq, Eq, serde::Deserialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            pub fn new(value: impl Into<String>) -> Self {
                Self(value.into())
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
    #[test]
    fn debug_is_redacted() {
        let caller = super::ModelCaller::Job {
            lease: super::LeaseToken::new("hunter2"),
        };
        assert!(!format!("{caller:?}").contains("hunter2"));
    }
}
