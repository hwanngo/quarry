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
