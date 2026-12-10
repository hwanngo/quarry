//! Login, registration and `GET /api/me`.

use axum::Json;
use axum::extract::State;
use quarry_core::{ErrorCode, MemberRole, QuarryError, UserId, WorkspaceId};
use serde::{Deserialize, Serialize};
use sqlx::Row;

use crate::auth::{Identity, hash_password, verify_password};
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

#[derive(Debug, Deserialize)]
pub struct LoginRequest {
    pub email: String,
    pub password: String,
    /// Which workspace to act in. Omitted means the only one the user is in;
    /// a user in several must choose, because a token is scoped to one.
    #[serde(default)]
    pub workspace: Option<uuid::Uuid>,
}

#[derive(Debug, Serialize)]
pub struct LoginResponse {
    pub token: String,
    pub expires_in: i64,
    pub user: UserInfo,
    /// Every workspace this user belongs to, so the frontend can offer a
    /// switcher without a second round trip.
    pub workspaces: Vec<WorkspaceInfo>,
}

#[derive(Debug, Serialize)]
pub struct UserInfo {
    pub id: UserId,
    pub email: String,
    pub name: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct WorkspaceInfo {
    pub id: WorkspaceId,
    pub name: String,
    pub slug: String,
    pub role: MemberRole,
}

pub async fn login(
    State(state): State<AppState>,
    Json(req): Json<LoginRequest>,
) -> ApiResult<Json<LoginResponse>> {
    // One error for "no such user" and "wrong password", so the endpoint is
    // not a way to enumerate accounts.
    let unauthorized = || ApiError(QuarryError::new(ErrorCode::Unauthorized));

    let row = sqlx::query(
        "SELECT id, email, display_name, password_hash FROM users \
          WHERE lower(email) = lower($1)",
    )
    .bind(req.email.trim())
    .fetch_optional(&state.db)
    .await?;

    let Some(row) = row else {
        // Still spend the time a hash check would take, so a missing account
        // is not detectable by how fast the answer comes back.
        let _ = verify_password(&req.password, DUMMY_HASH);
        return Err(unauthorized());
    };

    let hash: String = row.try_get("password_hash").map_err(ApiError::from)?;
    if !verify_password(&req.password, &hash) {
        return Err(unauthorized());
    }

    let user_id = UserId::from(row.try_get::<uuid::Uuid, _>("id").map_err(ApiError::from)?);
    let email: String = row.try_get("email").map_err(ApiError::from)?;
    let workspaces = memberships_of(&state, user_id).await?;

    if workspaces.is_empty() {
        return Err(ApiError(
            QuarryError::new(ErrorCode::Forbidden).detail("this user is in no workspace"),
        ));
    }

    let chosen = match req.workspace {
        Some(id) => workspaces
            .iter()
            .find(|w| w.id.as_uuid() == id)
            // Asking for a workspace you are not in is a 404, not a 403: the
            // answer must not confirm that the workspace exists.
            .ok_or_else(|| ApiError(QuarryError::new(ErrorCode::NotFound)))?,
        None => &workspaces[0],
    };

    let identity = Identity {
        user_id,
        workspace_id: chosen.id,
        email: email.clone(),
        role: chosen.role,
    };

    Ok(Json(LoginResponse {
        token: state.tokens.issue(&identity).map_err(ApiError)?,
        expires_in: state.tokens.ttl_seconds(),
        user: UserInfo {
            id: user_id,
            email,
            name: row
                .try_get::<String, _>("display_name")
                .ok()
                .filter(|s| !s.is_empty()),
        },
        workspaces,
    }))
}

/// A valid Argon2 hash of a value nobody can produce, used to keep the
/// timing of a failed login the same whether or not the account exists.
const DUMMY_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$c29tZXNhbHRzb21lc2FsdA$\
                          2eGsU7Zr6vB7vXrP0r6ZrqF6cO7zE5Qp4kK0u4lD9yQ";

#[derive(Debug, Deserialize)]
pub struct RegisterRequest {
    pub email: String,
    pub password: String,
    #[serde(default)]
    pub name: Option<String>,
    /// Name for the workspace created alongside the first user.
    #[serde(default)]
    pub workspace_name: Option<String>,
}

/// Create the first user and their workspace.
///
/// Open registration on a self-hosted box is a way in, so this is refused
/// unless the operator switched it on — except for the very first user, who
/// has to come from somewhere.
pub async fn register(
    State(state): State<AppState>,
    Json(req): Json<RegisterRequest>,
) -> ApiResult<Json<LoginResponse>> {
    let existing: i64 = sqlx::query_scalar("SELECT count(*) FROM users")
        .fetch_one(&state.db)
        .await?;

    if existing > 0 && !state.allow_registration {
        return Err(ApiError(QuarryError::new(ErrorCode::Forbidden).detail(
            "registration is closed; set QUARRY_ALLOW_REGISTRATION=1 to open it",
        )));
    }

    let email = req.email.trim().to_lowercase();
    if !email.contains('@') || email.len() < 3 {
        return Err(ApiError(
            QuarryError::new(ErrorCode::ValidationFailed).param("field", "email"),
        ));
    }
    let hash = hash_password(&req.password).map_err(ApiError)?;

    let mut tx = state.db.begin().await?;

    let user_id = UserId::new();
    let inserted = sqlx::query(
        "INSERT INTO users (id, email, display_name, password_hash) \
         VALUES ($1,$2,coalesce($3, ''),$4) ON CONFLICT (email) DO NOTHING",
    )
    .bind(user_id.as_uuid())
    .bind(&email)
    .bind(&req.name)
    .bind(&hash)
    .execute(&mut *tx)
    .await?;

    if inserted.rows_affected() == 0 {
        return Err(ApiError(
            QuarryError::new(ErrorCode::Conflict).param("field", "email"),
        ));
    }

    let workspace_id = WorkspaceId::new();
    let name = req
        .workspace_name
        .unwrap_or_else(|| "My workspace".to_string());
    let slug = slugify(&name, workspace_id);
    sqlx::query("INSERT INTO workspaces (id, name, slug) VALUES ($1,$2,$3)")
        .bind(workspace_id.as_uuid())
        .bind(&name)
        .bind(&slug)
        .execute(&mut *tx)
        .await?;

    // The first user of a workspace is its admin; nobody else can grant it.
    sqlx::query("INSERT INTO memberships (user_id, workspace_id, role) VALUES ($1,$2,'admin')")
        .bind(user_id.as_uuid())
        .bind(workspace_id.as_uuid())
        .execute(&mut *tx)
        .await?;

    tx.commit().await?;

    let identity = Identity {
        user_id,
        workspace_id,
        email: email.clone(),
        role: MemberRole::Admin,
    };
    Ok(Json(LoginResponse {
        token: state.tokens.issue(&identity).map_err(ApiError)?,
        expires_in: state.tokens.ttl_seconds(),
        user: UserInfo {
            id: user_id,
            email,
            name: req.name,
        },
        workspaces: vec![WorkspaceInfo {
            id: workspace_id,
            name,
            slug,
            role: MemberRole::Admin,
        }],
    }))
}

#[derive(Debug, Serialize)]
pub struct Me {
    pub user: UserInfo,
    pub workspace: WorkspaceId,
    pub role: MemberRole,
    pub workspaces: Vec<WorkspaceInfo>,
}

pub async fn me(State(state): State<AppState>, identity: Identity) -> ApiResult<Json<Me>> {
    Ok(Json(Me {
        user: UserInfo {
            id: identity.user_id,
            email: identity.email.clone(),
            name: sqlx::query_scalar::<_, String>("SELECT display_name FROM users WHERE id = $1")
                .bind(identity.user_id.as_uuid())
                .fetch_optional(&state.db)
                .await?
                .filter(|s| !s.is_empty()),
        },
        workspace: identity.workspace_id,
        role: identity.role,
        workspaces: memberships_of(&state, identity.user_id).await?,
    }))
}

pub(crate) async fn memberships_of(
    state: &AppState,
    user_id: UserId,
) -> ApiResult<Vec<WorkspaceInfo>> {
    let rows = sqlx::query(
        "SELECT w.id, w.name, w.slug, m.role::text AS role \
           FROM memberships m JOIN workspaces w ON w.id = m.workspace_id \
          WHERE m.user_id = $1 ORDER BY w.created_at",
    )
    .bind(user_id.as_uuid())
    .fetch_all(&state.db)
    .await?;

    Ok(rows
        .iter()
        .map(|r| {
            Ok(WorkspaceInfo {
                id: WorkspaceId::from(r.try_get::<uuid::Uuid, _>("id")?),
                name: r.try_get("name")?,
                slug: r.try_get("slug")?,
                // A role that does not parse falls back to the LEAST
                // privileged one, not to a default that grants more. This
                // `unwrap_or` is a security decision, not a masked decode.
                role: MemberRole::parse(&r.try_get::<String, _>("role")?)
                    .unwrap_or(MemberRole::Viewer),
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()?)
}

/// A URL-safe slug, with part of the id appended so two workspaces of the same
/// name do not collide.
///
/// The suffix comes from the END of the UUID, not the start. These are UUIDv7:
/// the leading hex digits are a millisecond timestamp, so two workspaces
/// created in the same millisecond would share a prefix — and `slug` is
/// UNIQUE, so the second registration would fail with a conflict nobody could
/// explain.
fn slugify(name: &str, id: WorkspaceId) -> String {
    let base: String = name
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let mut base = base.trim_matches('-').to_string();
    while base.contains("--") {
        base = base.replace("--", "-");
    }

    let hex = id.as_uuid().simple().to_string();
    let suffix = &hex[hex.len() - 12..];
    if base.is_empty() {
        format!("workspace-{suffix}")
    } else {
        format!("{}-{suffix}", base.chars().take(40).collect::<String>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_dummy_hash_is_a_valid_argon2_hash() {
        // If it were malformed, the timing-equalising check would return
        // early and the endpoint would leak which accounts exist.
        assert!(!verify_password("anything", DUMMY_HASH));
        assert!(DUMMY_HASH.starts_with("$argon2id$"));
        assert!(
            argon2::PasswordHash::new(DUMMY_HASH).is_ok(),
            "the dummy hash must parse, or the comparison is skipped"
        );
    }

    #[test]
    fn a_slug_is_url_safe_and_unique_per_workspace() {
        let s = slugify("Acme Việt Nam", WorkspaceId::new());
        assert!(
            s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'),
            "{s}"
        );
        assert!(s.starts_with("acme-vi-t-nam-"));
        assert!(!s.contains("--"), "runs of separators collapse: {s}");
    }

    #[test]
    fn two_workspaces_registered_in_the_same_millisecond_get_different_slugs() {
        // UUIDv7 puts a millisecond timestamp in the leading digits, so a
        // prefix-based suffix would collide here — and `slug` is UNIQUE, so
        // the second registration would fail.
        let mut seen = std::collections::HashSet::new();
        for _ in 0..500 {
            assert!(
                seen.insert(slugify("Acme", WorkspaceId::new())),
                "two ids produced the same slug"
            );
        }
    }

    #[test]
    fn an_empty_name_still_produces_a_slug() {
        let s = slugify("...", WorkspaceId::new());
        assert!(s.starts_with("workspace-"), "{s}");
    }
}
