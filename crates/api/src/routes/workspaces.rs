//! `GET /api/workspaces` — which workspaces the caller belongs to.

use axum::Json;
use axum::extract::State;

use crate::auth::Identity;
use crate::error::ApiResult;
use crate::routes::auth::{WorkspaceInfo, memberships_of};
use crate::state::AppState;

pub async fn list(
    State(state): State<AppState>,
    identity: Identity,
) -> ApiResult<Json<Vec<WorkspaceInfo>>> {
    // Derived from the caller's own memberships, so there is no way to ask
    // about someone else's.
    Ok(Json(memberships_of(&state, identity.user_id).await?))
}
