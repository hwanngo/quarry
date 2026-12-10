//! Typed ids. A `RunId` can never be passed where a `SourceId` belongs — the
//! compiler catches the swap that a bare `Uuid` everywhere would not.

use std::fmt;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

macro_rules! typed_id {
    ($(#[$m:meta])* $name:ident) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub Uuid);

        impl $name {
            /// UUIDv7: time-ordered, so index locality stays good and rows
            /// sort by creation without a second column.
            pub fn new() -> Self {
                Self(Uuid::now_v7())
            }

            pub fn as_uuid(&self) -> Uuid {
                self.0
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl From<Uuid> for $name {
            fn from(u: Uuid) -> Self {
                Self(u)
            }
        }

        impl From<$name> for Uuid {
            fn from(id: $name) -> Uuid {
                id.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }

        impl std::str::FromStr for $name {
            type Err = uuid::Error;
            fn from_str(s: &str) -> Result<Self, Self::Err> {
                Ok(Self(Uuid::parse_str(s)?))
            }
        }

        impl schemars::JsonSchema for $name {
            fn schema_name() -> std::borrow::Cow<'static, str> {
                std::borrow::Cow::Borrowed(stringify!($name))
            }
            fn json_schema(_g: &mut schemars::SchemaGenerator) -> schemars::Schema {
                schemars::json_schema!({ "type": "string", "format": "uuid" })
            }
        }
    };
}

typed_id!(
    /// One tenant. Every row in Quarry's own database carries this.
    WorkspaceId
);
typed_id!(UserId);
typed_id!(
    /// A configured data source (a Postgres database, a folder of CSVs…).
    SourceId
);
typed_id!(ConversationId);
typed_id!(
    /// One question answered end to end.
    RunId
);
typed_id!(StepId);
typed_id!(ActionId);
typed_id!(SchemaEntryId);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_time_ordered() {
        let a = RunId::new();
        let b = RunId::new();
        assert!(a < b, "v7 ids must sort by creation time");
    }

    #[test]
    fn ids_round_trip_as_bare_strings() {
        let id = SourceId::new();
        let json = serde_json::to_string(&id).unwrap();
        // transparent: no wrapper object in the API payload
        assert!(json.starts_with('"'));
        assert_eq!(serde_json::from_str::<SourceId>(&json).unwrap(), id);
    }
}

/// What a member may do in a workspace.
///
/// Three levels, because two is not enough: asking questions is safe, pointing
/// Quarry at a new database is not, and inviting people is different again.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    serde::Serialize,
    serde::Deserialize,
    schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum MemberRole {
    /// Manage members, sources and verified queries.
    Admin,
    /// Add and sync sources, annotate the schema, approve actions.
    Analyst,
    /// Ask questions and read runs. Changes nothing.
    Viewer,
}

impl MemberRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Admin => "admin",
            Self::Analyst => "analyst",
            Self::Viewer => "viewer",
        }
    }

    /// Parse the value as stored in Postgres' `member_role` enum.
    ///
    /// An unknown value is `None` rather than a default: silently treating an
    /// unrecognised role as `viewer` would be a quiet downgrade, and as
    /// `admin` a quiet escalation.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "admin" => Some(Self::Admin),
            "analyst" => Some(Self::Analyst),
            "viewer" => Some(Self::Viewer),
            _ => None,
        }
    }
}

#[cfg(test)]
mod role_tests {
    use super::*;

    #[test]
    fn the_role_spelling_matches_the_postgres_enum() {
        // A mismatch here is a login that fails for one role only, which is
        // the kind of bug that reaches production.
        for r in [MemberRole::Admin, MemberRole::Analyst, MemberRole::Viewer] {
            assert_eq!(MemberRole::parse(r.as_str()), Some(r));
            assert_eq!(serde_json::to_value(r).unwrap(), r.as_str());
        }
        assert_eq!(MemberRole::parse("owner"), None);
    }
}
