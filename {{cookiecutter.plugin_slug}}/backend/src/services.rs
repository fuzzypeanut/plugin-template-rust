//! Calls between applications (platform contract contracts/services/v1.md).
//!
//! The FuzzyPeanut SDK signs the proofs, asks Authorization who calls and carries this plugin's own calls. Never verify a
//! token or sign a proof here.

use axum::http::{HeaderMap, Method, header};
use fuzzypeanut_sdk::services::{Caller, Direction, Kind, ServiceCall, Services, TOKEN_HEADER};

use crate::Fault;

/// A verified call of another application under a grant. No member is involved and none may be assumed.
pub struct GrantCall {
    pub organization: String,
    pub caller: String,
    pub destination: String,
    grant: String,
    verified: ServiceCall,
}

/// The interface, major version and direction that an operation of this plugin belongs to.
pub struct Offer {
    pub interface: &'static str,
    pub major: u32,
    pub direction: Direction,
}

/// Verify a call by grant. `operation` is the path below the offered route with its query, `body` the exact bytes that
/// arrived.
pub async fn by_grant(services: &Services, headers: &HeaderMap, method: &Method, operation: &str, body: &[u8], offer: &Offer)
    -> Result<GrantCall, Fault>
{
    let mut tokens = headers.get_all(TOKEN_HEADER).iter();
    let (Some(token), None) = (tokens.next(), tokens.next()) else { return Err(Fault::Unauthorized) };
    if headers.contains_key(header::COOKIE) { return Err(Fault::Unauthorized); }
    let token = token.to_str().map_err(|_| Fault::Unauthorized)?;
    let authorization = headers.get(header::AUTHORIZATION).map(|value| value.to_str()).transpose()
        .map_err(|_| Fault::Unauthorized)?;
    let verified = services.verify(token, method, operation, body, authorization).await.map_err(|error| {
        if error.kind == Kind::Refused { return Fault::Forbidden; }
        eprintln!("WARNING a call was not verified: {:?} {}", error.kind, error.code);
        Fault::Unavailable
    })?;
    match verified.caller.clone() {
        Caller::Grant { grant_id, destination_id, direction, .. }
            if verified.interface == offer.interface && verified.major == offer.major && direction == offer.direction =>
            Ok(GrantCall {
                organization: verified.organization_id.clone(), caller: verified.caller_plugin_id.clone(),
                destination: destination_id, grant: grant_id, verified,
            }),
        _ => Err(Fault::Forbidden),
    }
}

/// Whether a lasting effect is still allowed: asks again when the verification is no longer fresh.
/// A verification does not say whether this application was disabled meanwhile. If an effect must never follow a
/// disabling, for example a payment or a deletion, ask `Services::grant_states` directly before the commit, even when the
/// verification is fresh. A short gap up to the commit remains.
pub async fn still_allowed(services: &Services, call: &GrantCall) -> Result<bool, Fault> {
    if call.verified.current() { return Ok(true); }
    match services.grant_states(&[&call.grant]).await {
        Ok(states) => Ok(states.allows(&call.grant)),
        Err(error) => {
            eprintln!("WARNING the state of a grant is unavailable: {:?} {}", error.kind, error.code);
            Err(Fault::Unavailable)
        }
    }
}
