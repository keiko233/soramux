//! Strongly-typed identifiers. All ids on the wire are UUIDv7 strings (docs/SPEC.md §5),
//! except [`ClusterId`] which is `"local"` or an Ed25519 fingerprint / alias.

use std::fmt;

use crate::CoreError;

macro_rules! uuid_id {
    ($(#[$meta:meta])* $name:ident, $kind:literal) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(uuid::Uuid);

        impl $name {
            /// Generates a new time-ordered (UUIDv7) id.
            #[must_use]
            pub fn new() -> Self {
                Self(uuid::Uuid::now_v7())
            }

            /// Parses an id received over the wire.
            ///
            /// # Errors
            /// Returns [`CoreError::InvalidId`] if `value` is not a UUIDv7 string.
            pub fn parse(value: &str) -> Result<Self, CoreError> {
                let invalid = |reason| CoreError::InvalidId { kind: $kind, value: value.to_owned(), reason };
                let id = uuid::Uuid::try_parse(value).map_err(|_| invalid("not a UUID"))?;
                if id.get_version_num() != 7 {
                    return Err(invalid("not a UUIDv7"));
                }
                Ok(Self(id))
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.hyphenated().fmt(f)
            }
        }
    };
}

uuid_id!(
    /// A soramux session (one managed agent process).
    SessionId,
    "session"
);
uuid_id!(
    /// A registered project (git repository root).
    ProjectId,
    "project"
);
uuid_id!(
    /// An isolated agent account profile.
    ProfileId,
    "profile"
);
uuid_id!(
    /// A human-in-the-loop ask (question, ACP permission or elicitation).
    AskId,
    "ask"
);
uuid_id!(
    /// A managed git worktree record.
    WorktreeId,
    "worktree"
);
uuid_id!(
    /// An inter-agent coordination message.
    MessageId,
    "message"
);
uuid_id!(
    /// A task status report.
    ReportId,
    "report"
);

/// Identifies a soramuxd cluster. `"local"` is the implicit default.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ClusterId(String);

impl ClusterId {
    /// The implicit id of the daemon a client is directly connected to.
    pub const LOCAL: &'static str = "local";

    /// Returns the local cluster id.
    #[must_use]
    pub fn local() -> Self {
        Self(Self::LOCAL.to_owned())
    }

    /// Parses an `x-cluster-id` header value; empty means local.
    ///
    /// # Errors
    /// Returns [`CoreError::InvalidId`] for non `[A-Za-z0-9._:-]` characters or > 128 bytes.
    pub fn parse(value: &str) -> Result<Self, CoreError> {
        let invalid = |reason| CoreError::InvalidId {
            kind: "cluster",
            value: value.to_owned(),
            reason,
        };
        if value.is_empty() {
            return Ok(Self::local());
        }
        if value.len() > 128 {
            return Err(invalid("longer than 128 bytes"));
        }
        if !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
        {
            return Err(invalid("contains characters outside [A-Za-z0-9._:-]"));
        }
        Ok(Self(value.to_owned()))
    }

    /// Whether this id refers to the directly-connected daemon.
    #[must_use]
    pub fn is_local(&self) -> bool {
        self.0 == Self::LOCAL
    }

    /// The raw string form.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ClusterId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_id_roundtrips_and_rejects_v4() {
        let id = SessionId::new();
        assert_eq!(SessionId::parse(&id.to_string()).unwrap(), id);
        assert!(SessionId::parse("6f1c2e8a-3b0e-4c8f-9a51-2d5f0c3e7b11").is_err());
        assert!(SessionId::parse("nope").is_err());
    }

    #[test]
    fn cluster_id_defaults_to_local() {
        assert!(ClusterId::parse("").unwrap().is_local());
        assert_eq!(
            ClusterId::parse("mac-mini.lan").unwrap().as_str(),
            "mac-mini.lan"
        );
        assert!(ClusterId::parse("bad id").is_err());
    }
}
