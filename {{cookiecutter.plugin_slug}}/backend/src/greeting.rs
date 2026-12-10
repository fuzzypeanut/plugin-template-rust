//! The example feature: each member keeps one greeting per organization.
//! Replace it with your own; keep the shape: authorize first, then scope every query
//! to the member's organization (and user, for personal data).

use std::sync::Arc;

use axum::{Json, body::Bytes, extract::State, http::{HeaderMap, header}};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{App, Fault, auth};

pub const DEFAULT: &str = "Hello, world!";
pub const MAX_CHARS: usize = 200;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Greeting {
    message: String,
    revision: i64,
    updated_at: Option<DateTime<Utc>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Update {
    message: String,
}

/// Trim and validate a greeting: 1 to 200 characters, no control characters.
pub fn validate(message: &str) -> Result<&str, Fault> {
    let message = message.trim();
    let length = message.chars().count();
    if length == 0 || length > MAX_CHARS || message.chars().any(char::is_control) {
        return Err(Fault::Invalid);
    }
    Ok(message)
}

pub async fn read(State(app): State<Arc<App>>, headers: HeaderMap) -> Result<Json<Greeting>, Fault> {
    let member = auth::member(&app.authorization, &headers).await?;
    let row: Option<(String, i64, DateTime<Utc>)> = sqlx::query_as(
        "SELECT message, revision, updated_at FROM greeting WHERE organization = $1 AND subject = $2")
        .bind(&member.organization).bind(member.subject)
        .fetch_optional(&app.db).await?;
    Ok(Json(match row {
        Some((message, revision, updated_at)) => Greeting { message, revision, updated_at: Some(updated_at) },
        None => Greeting { message: DEFAULT.into(), revision: 0, updated_at: None },
    }))
}

pub async fn write(State(app): State<Arc<App>>, headers: HeaderMap, body: Bytes) -> Result<Json<Greeting>, Fault> {
    // Authorize before reading the body, so unauthenticated callers learn nothing from validation errors.
    let member = auth::member(&app.authorization, &headers).await?;
    let json = headers.get(header::CONTENT_TYPE).and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.split(';').next() == Some("application/json"));
    let update: Update = if json { serde_json::from_slice(&body).map_err(|_| Fault::Invalid)? } else { return Err(Fault::Invalid) };
    let message = validate(&update.message)?;
    let (message, revision, updated_at): (String, i64, DateTime<Utc>) = sqlx::query_as(
        "INSERT INTO greeting (organization, subject, message) VALUES ($1, $2, $3)
         ON CONFLICT (organization, subject) DO UPDATE
             SET message = EXCLUDED.message, revision = greeting.revision + 1, updated_at = clock_timestamp()
         RETURNING message, revision, updated_at")
        .bind(&member.organization).bind(member.subject).bind(message)
        .fetch_one(&app.db).await?;
    Ok(Json(Greeting { message, revision, updated_at: Some(updated_at) }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_greetings() {
        assert_eq!(validate("  Hi there  ").ok(), Some("Hi there"));
        assert!(validate("   ").is_err());
        assert!(validate("line\nbreak").is_err());
        assert!(validate(&"é".repeat(MAX_CHARS)).is_ok());
        assert!(validate(&"é".repeat(MAX_CHARS + 1)).is_err());
    }
}
