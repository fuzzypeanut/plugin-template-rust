//! Request authorization. Every application request must pass `member` before it touches data.
//!
//! The Gateway authenticates the browser session and forwards one scoped delegation proof as
//! `Authorization: Bearer <proof>`. The plugin never trusts that proof on its own: it asks the
//! platform Authorization service, which verifies the signature, expiry, organization, route and
//! current policy for this exact proof. Only after an `allow` does the plugin use the claims.

use axum::http::{HeaderMap, header};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use fuzzypeanut_sdk::{Client, Error, ResourceReference};
use serde::Deserialize;
use uuid::Uuid;

use crate::{Fault, plugin};

/// The authenticated member a request acts for, valid only after Authorization allowed it.
pub struct Member {
    pub organization: String,
    pub subject: Uuid,
}

#[derive(Deserialize)]
struct Claims {
    sub: Uuid,
    organization_id: String,
}

/// Extract exactly one bearer proof. Cookies must never reach a workload; reject them.
fn proof(headers: &HeaderMap) -> Result<&str, Fault> {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let token = values.next().and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .filter(|value| !value.is_empty() && value.len() <= 4096)
        .ok_or(Fault::Unauthorized)?;
    if values.next().is_some() || headers.contains_key(header::COOKIE) {
        return Err(Fault::Unauthorized);
    }
    Ok(token)
}

/// Read the unverified claims, only to know what to ask Authorization about.
fn claims(token: &str) -> Result<Claims, Fault> {
    let mut parts = token.split('.');
    let (Some(_), Some(body), Some(_), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return Err(Fault::Unauthorized);
    };
    let bytes = URL_SAFE_NO_PAD.decode(body).map_err(|_| Fault::Unauthorized)?;
    serde_json::from_slice(&bytes).map_err(|_| Fault::Unauthorized)
}

/// Verify the delegation with the platform and return the member it authorizes.
pub async fn member(authorization: &Client, headers: &HeaderMap) -> Result<Member, Fault> {
    member_for(authorization, headers, plugin::ROUTE, plugin::PERMISSION).await
}

/// The same for a handler that is mounted under another route registration of plugin.json, with its permission.
pub async fn member_for(authorization: &Client, headers: &HeaderMap, route: &str, permission: &str) -> Result<Member, Fault> {
    let token = proof(headers)?;
    let claims = claims(token)?;
    let resource = ResourceReference {
        organization_id: claims.organization_id.clone(),
        owner: plugin::PLUGIN.into(),
        resource_type: "platform.route".into(),
        id: route.into(),
        capability_version: "1.0.0".into(),
    };
    match authorization.authorization(permission, &resource, token).await {
        Ok(true) => Ok(Member { organization: claims.organization_id, subject: claims.sub }),
        Ok(false) | Err(Error::Api { status: 401 | 403, .. }) => Err(Fault::Forbidden),
        // Fail closed: if the authority cannot answer, nothing is served.
        Err(_) => Err(Fault::Unavailable),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn token(claims: &str) -> String {
        format!("e30.{}.c2ln", URL_SAFE_NO_PAD.encode(claims))
    }

    #[test]
    fn accepts_one_bearer_proof() {
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer a.b.c"));
        assert_eq!(proof(&headers).ok(), Some("a.b.c"));
    }

    #[test]
    fn rejects_missing_duplicate_or_cookie_credentials() {
        assert!(proof(&HeaderMap::new()).is_err());
        let mut headers = HeaderMap::new();
        headers.append(header::AUTHORIZATION, HeaderValue::from_static("Bearer a.b.c"));
        headers.append(header::AUTHORIZATION, HeaderValue::from_static("Bearer d.e.f"));
        assert!(proof(&headers).is_err());
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer a.b.c"));
        headers.insert(header::COOKIE, HeaderValue::from_static("session=1"));
        assert!(proof(&headers).is_err());
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, HeaderValue::from_static("Basic a.b.c"));
        assert!(proof(&headers).is_err());
    }

    #[test]
    fn reads_claims_from_a_three_part_proof() {
        let value = claims(&token(r#"{"sub":"7d1f8a52-6c0e-4f7e-9b1e-2f5d4c3b2a10","organization_id":"org-1"}"#));
        assert_eq!(value.ok().map(|c| c.organization_id), Some("org-1".into()));
        assert!(claims("only.two").is_err());
        assert!(claims(&token(r#"{"sub":"not-a-uuid","organization_id":"org-1"}"#)).is_err());
    }
}
