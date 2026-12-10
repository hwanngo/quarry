//! Authentication and the tenant boundary.
//!
//! The rule the rest of the API depends on: the workspace a request acts in
//! comes from the verified token, never from the path or the body. A handler
//! that takes a workspace id from the caller is a cross-tenant read waiting to
//! happen, so handlers receive an `Identity` instead and cannot ask for one.

use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier};
use axum::extract::{Request, State};
use axum::http::header::AUTHORIZATION;
use axum::middleware::Next;
use axum::response::Response;
use chrono::{Duration, Utc};
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, encode};
use quarry_core::{ErrorCode, MemberRole, QuarryError, Result, UserId, WorkspaceId};
use serde::{Deserialize, Serialize};

use crate::error::ApiError;
use crate::state::AppState;

/// Who is calling, and where they may act.
#[derive(Debug, Clone)]
pub struct Identity {
    pub user_id: UserId,
    pub workspace_id: WorkspaceId,
    pub email: String,
    pub role: MemberRole,
}

impl Identity {
    /// Refuse anything an analyst may not do.
    pub fn require_admin(&self) -> Result<()> {
        if self.role == MemberRole::Admin {
            Ok(())
        } else {
            Err(QuarryError::new(ErrorCode::Forbidden)
                .param("required_role", "admin")
                .param("role", self.role.as_str()))
        }
    }

    /// Refuse a viewer: asking questions is allowed, changing sources is not.
    pub fn require_analyst(&self) -> Result<()> {
        if matches!(self.role, MemberRole::Admin | MemberRole::Analyst) {
            Ok(())
        } else {
            Err(QuarryError::new(ErrorCode::Forbidden)
                .param("required_role", "analyst")
                .param("role", self.role.as_str()))
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Claims {
    /// User id.
    pub sub: String,
    /// Workspace this token acts in. A user in two workspaces gets two
    /// tokens rather than one token that can reach both.
    pub ws: String,
    pub email: String,
    pub role: String,
    pub exp: i64,
    pub iat: i64,
}

/// Signing and verifying session tokens.
#[derive(Clone)]
pub struct TokenSigner {
    encoding: EncodingKey,
    decoding: DecodingKey,
    ttl: Duration,
}

impl std::fmt::Debug for TokenSigner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never Debug the key material.
        f.debug_struct("TokenSigner")
            .field("ttl", &self.ttl)
            .finish_non_exhaustive()
    }
}

impl TokenSigner {
    /// `secret` must be at least 32 bytes. A short secret is refused at
    /// startup rather than quietly accepted — a guessable signing key makes
    /// every other check here decorative.
    pub fn new(secret: &[u8], ttl_hours: i64) -> Result<Self> {
        if secret.len() < 32 {
            return Err(QuarryError::new(ErrorCode::ConfigInvalid)
                .param("field", "auth.jwt_secret")
                .detail("the signing secret must be at least 32 bytes"));
        }
        let key_error = |e: jsonwebtoken::errors::Error| {
            QuarryError::new(ErrorCode::ConfigInvalid)
                .param("field", "auth.jwt_secret")
                .detail(e)
        };
        Ok(Self {
            encoding: EncodingKey::from_secret(secret).map_err(key_error)?,
            decoding: DecodingKey::from_secret(secret).map_err(key_error)?,
            ttl: Duration::hours(ttl_hours),
        })
    }

    pub fn issue(&self, id: &Identity) -> Result<String> {
        let now = Utc::now();
        let claims = Claims {
            sub: id.user_id.as_uuid().to_string(),
            ws: id.workspace_id.as_uuid().to_string(),
            email: id.email.clone(),
            role: id.role.as_str().to_string(),
            iat: now.timestamp(),
            exp: (now + self.ttl).timestamp(),
        };
        encode(&Header::new(Algorithm::HS256), &claims, &self.encoding)
            .map_err(|e| QuarryError::new(ErrorCode::Internal).detail(e))
    }

    pub fn verify(&self, token: &str) -> Result<Identity> {
        let data = decode::<Claims>(token, &self.decoding, &Validation::new(Algorithm::HS256))
            .map_err(|e| QuarryError::new(ErrorCode::Unauthorized).detail(e))?;
        let c = data.claims;
        Ok(Identity {
            user_id: UserId::from(
                c.sub
                    .parse::<uuid::Uuid>()
                    .map_err(|_| QuarryError::new(ErrorCode::Unauthorized))?,
            ),
            workspace_id: WorkspaceId::from(
                c.ws.parse::<uuid::Uuid>()
                    .map_err(|_| QuarryError::new(ErrorCode::Unauthorized))?,
            ),
            email: c.email,
            role: MemberRole::parse(&c.role).ok_or_else(|| {
                QuarryError::new(ErrorCode::Unauthorized).detail("unknown role in token")
            })?,
        })
    }

    pub fn ttl_seconds(&self) -> i64 {
        self.ttl.num_seconds()
    }
}

/// Hash a password for storage. Argon2id with the library defaults.
pub fn hash_password(password: &str) -> Result<String> {
    if password.chars().count() < 12 {
        return Err(QuarryError::new(ErrorCode::ValidationFailed)
            .param("field", "password")
            .param("min_length", "12"));
    }
    // The salt is generated inside hash_password, from the OS RNG.
    Argon2::default()
        .hash_password(password.as_bytes())
        .map(|h| h.to_string())
        .map_err(|e| QuarryError::new(ErrorCode::Internal).detail(e))
}

/// Check a password. A wrong password and an unknown user must look the same
/// from outside, so this returns the same error for both and the caller does
/// not branch on which.
pub fn verify_password(password: &str, hash: &str) -> bool {
    match PasswordHash::new(hash) {
        Ok(parsed) => Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok(),
        Err(_) => false,
    }
}

/// Middleware: require a valid bearer token and attach the `Identity`.
pub async fn require_auth(
    State(state): State<AppState>,
    mut req: Request,
    next: Next,
) -> std::result::Result<Response, ApiError> {
    let token = req
        .headers()
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| {
            ApiError(
                QuarryError::new(ErrorCode::Unauthorized)
                    .detail("expected an Authorization: Bearer header"),
            )
        })?;

    let identity = state.tokens.verify(token).map_err(ApiError)?;

    // The token says which workspace, but membership can have been revoked
    // since it was issued. Checking here means no handler has to.
    let still_a_member: Option<(String,)> = sqlx::query_as(
        "SELECT role::text FROM memberships WHERE user_id = $1 AND workspace_id = $2",
    )
    .bind(identity.user_id.as_uuid())
    .bind(identity.workspace_id.as_uuid())
    .fetch_optional(&state.db)
    .await
    .map_err(ApiError::from)?;

    let Some((role,)) = still_a_member else {
        return Err(ApiError(
            QuarryError::new(ErrorCode::Unauthorized).detail("membership was revoked"),
        ));
    };

    // The stored role wins over the one in the token, so a demotion takes
    // effect immediately rather than at token expiry.
    let identity = Identity {
        role: MemberRole::parse(&role).unwrap_or(MemberRole::Viewer),
        ..identity
    };

    req.extensions_mut().insert(identity);
    Ok(next.run(req).await)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signer() -> TokenSigner {
        TokenSigner::new(&[7u8; 32], 24).expect("32 bytes is enough")
    }

    fn identity(role: MemberRole) -> Identity {
        Identity {
            user_id: UserId::new(),
            workspace_id: WorkspaceId::new(),
            email: "a@example.com".into(),
            role,
        }
    }

    #[test]
    fn a_short_signing_secret_is_refused_at_startup() {
        // Accepting it would make every other check here decorative.
        let err = TokenSigner::new(b"short", 24).unwrap_err();
        assert_eq!(err.code, ErrorCode::ConfigInvalid);
        assert_eq!(
            err.params.get("field").map(String::as_str),
            Some("auth.jwt_secret")
        );
    }

    #[test]
    fn a_token_round_trips_with_its_workspace_and_role() {
        let s = signer();
        let id = identity(MemberRole::Analyst);
        let back = s.verify(&s.issue(&id).unwrap()).unwrap();
        assert_eq!(back.user_id, id.user_id);
        assert_eq!(
            back.workspace_id, id.workspace_id,
            "the tenant travels in the token"
        );
        assert_eq!(back.role, MemberRole::Analyst);
    }

    #[test]
    fn a_token_signed_with_another_key_is_refused() {
        let token = signer().issue(&identity(MemberRole::Admin)).unwrap();
        let other = TokenSigner::new(&[9u8; 32], 24).unwrap();
        assert_eq!(
            other.verify(&token).unwrap_err().code,
            ErrorCode::Unauthorized
        );
    }

    #[test]
    fn an_expired_token_is_refused() {
        let s = TokenSigner::new(&[7u8; 32], -1).unwrap();
        let token = s.issue(&identity(MemberRole::Admin)).unwrap();
        assert_eq!(s.verify(&token).unwrap_err().code, ErrorCode::Unauthorized);
    }

    #[test]
    fn garbage_is_refused_rather_than_panicking() {
        for t in ["", "x", "a.b.c", "Bearer whatever"] {
            assert!(signer().verify(t).is_err(), "{t:?} was accepted");
        }
    }

    #[test]
    fn a_viewer_may_ask_questions_but_not_change_sources() {
        let viewer = identity(MemberRole::Viewer);
        assert!(viewer.require_analyst().is_err());
        assert!(viewer.require_admin().is_err());

        let analyst = identity(MemberRole::Analyst);
        assert!(analyst.require_analyst().is_ok());
        assert!(
            analyst.require_admin().is_err(),
            "an analyst is not an admin"
        );

        let admin = identity(MemberRole::Admin);
        assert!(admin.require_analyst().is_ok());
        assert!(admin.require_admin().is_ok());
    }

    #[test]
    fn a_refusal_names_the_role_that_was_needed() {
        // So the frontend can say "ask an admin" rather than "forbidden".
        let err = identity(MemberRole::Viewer).require_analyst().unwrap_err();
        assert_eq!(
            err.params.get("required_role").map(String::as_str),
            Some("analyst")
        );
        assert_eq!(err.params.get("role").map(String::as_str), Some("viewer"));
    }

    #[test]
    fn a_password_hash_is_salted_so_two_equal_passwords_differ() {
        let a = hash_password("correct horse battery").unwrap();
        let b = hash_password("correct horse battery").unwrap();
        assert_ne!(
            a, b,
            "an unsalted hash makes a stolen table a rainbow-table job"
        );
        assert!(verify_password("correct horse battery", &a));
        assert!(verify_password("correct horse battery", &b));
        assert!(!verify_password("correct horse batter", &a));
    }

    #[test]
    fn a_short_password_is_refused() {
        assert_eq!(
            hash_password("short")
                .unwrap_err()
                .params
                .get("min_length")
                .map(String::as_str),
            Some("12")
        );
    }

    #[test]
    fn a_malformed_stored_hash_fails_closed() {
        // A corrupted row must not become a way in.
        assert!(!verify_password("anything", "not-a-hash"));
        assert!(!verify_password("anything", ""));
    }

    #[test]
    fn the_hash_does_not_contain_the_password() {
        let h = hash_password("correct horse battery").unwrap();
        assert!(!h.contains("correct"));
        assert!(h.starts_with("$argon2id$"));
    }
}
