//! The example of a used service: this plugin sends test messages to applications that receive email.
//!
//! It uses the platform interface fp.mail.receiver with `"providers": "many"`, so an administrator chooses among all
//! applications that provide it. The pattern for every call without a member:
//!
//! 1. The page finds the providers and their destinations, and an administrator requests a grant there. The grant
//!    works only after it is confirmed in the Administrative Shell.
//! 2. A message is stored first and sent by a worker, so nothing is lost when the other application is away.
//! 3. The same message keeps the same deliveryId, so repeating it after a lost answer has one effect.
//!
//! The plugin starts, stays healthy and keeps its work when no provider exists or answers.

use std::{sync::Arc, time::Duration};

use axum::{Json, body::Bytes, extract::{Path, State}, http::{HeaderMap, Method}};
use chrono::{DateTime, Utc};
use fuzzypeanut_sdk::services::{self as sdk, Answer, Kind, ServiceError, Services, retry_pause};
use ring::digest::{SHA256, digest};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::{App, Fault, auth, greeting::validate, plugin};

const INTERFACE: &str = "fp.mail.receiver";
const MAJOR: u32 = 1;
pub const WORKERS: usize = 2;
const IDLE: Duration = Duration::from_secs(2);
/// Longer than one call can take, so that a second worker never repeats a call that still runs.
const CLAIM_SECONDS: f64 = 60.0;
const MAX_PAUSE: Duration = Duration::from_secs(86_400);

#[derive(sqlx::FromRow)]
struct Message {
    organization: String,
    id: Uuid,
    grant_id: Uuid,
    body: String,
    created_at: DateTime<Utc>,
    attempts: i32,
}

/// The request body, the same for every attempt.
fn delivery(message: &Message) -> Vec<u8> {
    let content: String = digest(&SHA256, message.body.as_bytes()).as_ref().iter().map(|byte| format!("{byte:02x}")).collect();
    json!({
        "deliveryId": message.id, "contentDigest": content,
        "messageId": message.id, "routeId": message.grant_id, "routeRevision": 1,
        "receivedAt": message.created_at, "test": true, "hops": 0,
        "envelope": {"routedAddress": "example@plugin.invalid"}, "headers": {"subject": "Test message"},
        "security": {"senderVerified": false, "checks": []},
        "text": {"value": message.body, "bytes": message.body.len()}, "attachments": [], "attachmentsOmitted": false,
    }).to_string().into_bytes()
}

/// The new state and code for an answer of the provider.
fn outcome(message: Uuid, status: u16, value: &Value) -> (&'static str, Option<String>) {
    // As in the contract. PostgreSQL could not store every text.
    let known = |code: &&str| code.len() <= 64 && code.starts_with(|c: char| c.is_ascii_uppercase())
        && code.bytes().all(|b| b.is_ascii_uppercase() || b == b'_');
    let code = value["code"].as_str().filter(known).unwrap_or("UNEXPECTED_ANSWER").to_owned();
    match status {
        200 if value["deliveryId"] == message.to_string()
            && matches!(value["disposition"].as_str(), Some("accepted" | "already-accepted")) => ("accepted", None),
        409 | 422 => ("failed", Some(code)),
        404 => ("held", Some(code)),
        _ => ("queued", Some(code)),
    }
}

/// The pause that the provider asked for, in the body or the header, or none.
fn asked_pause(header: Option<&str>, value: &Value) -> Duration {
    let header = header.filter(|text| text.len() < 10 && text.bytes().all(|b| b.is_ascii_digit())).and_then(|text| text.parse().ok());
    let seconds = header.unwrap_or(0).max(value["retryAfterSeconds"].as_u64().unwrap_or(0));
    Duration::from_secs(seconds).min(MAX_PAUSE)
}

struct Outcome {
    state: &'static str,
    code: Option<String>,
    pause: Duration,
    /// The provider may have stored the message although nobody knows.
    uncertain: bool,
}

/// What one attempt means: the new state, a code, and the pause before the next attempt.
fn concluded(message: &Message, result: Result<Answer, ServiceError>) -> Outcome {
    let attempts = message.attempts.unsigned_abs();
    match result {
        Err(error) => Outcome {
            // A decision is final, except that a requested grant can still be confirmed. After anything else, also after
            // a lost answer, this interface allows a repeat with the same deliveryId.
            state: if error.kind == Kind::Refused && error.code != "NOT_CONFIRMED" { "held" } else { "queued" },
            pause: retry_pause(attempts, Some(&error)),
            uncertain: error.kind == Kind::Unknown,
            code: Some(error.code),
        },
        Ok(answer) => {
            let value = serde_json::from_slice(&answer.body).unwrap_or(Value::Null);
            let (state, code) = outcome(message.id, answer.status, &value);
            Outcome {
                state,
                pause: retry_pause(attempts, None).max(asked_pause(answer.retry_after.as_deref(), &value)),
                uncertain: code.as_deref() == Some("UNEXPECTED_ANSWER"),
                code,
            }
        }
    }
}

/// Take one due message, send it and store the result. False when there is none.
/// A message that is still marked as being sent had an attempt without a stored result, so it may have arrived.
async fn step(db: &PgPool, services: &Services) -> Result<bool, sqlx::Error> {
    let message: Option<Message> = sqlx::query_as(
        "UPDATE outbox SET attempts = attempts + 1, sending = true, uncertain = uncertain OR sending,
             due_at = clock_timestamp() + make_interval(secs => $1)
         WHERE (organization, id) = (SELECT organization, id FROM outbox
             WHERE state = 'queued' AND due_at <= clock_timestamp()
             ORDER BY due_at LIMIT 1 FOR UPDATE SKIP LOCKED)
         RETURNING organization, id, grant_id, body, created_at, attempts")
        .bind(CLAIM_SECONDS).fetch_optional(db).await?;
    let Some(message) = message else { return Ok(false) };
    let request = sdk::Request {
        method: Method::POST, operation: "/deliveries", body: delivery(&message), content_type: Some("application/json"),
        ..Default::default()
    };
    let result = concluded(&message, services.call(&message.grant_id.to_string(), request).await);
    // Nothing is given up without a person: after its time, a message is held.
    sqlx::query(
        "UPDATE outbox SET
             state = CASE WHEN $4 = 'queued' AND try_until < clock_timestamp() THEN 'held' ELSE $4 END,
             code = $5, due_at = clock_timestamp() + make_interval(secs => $6),
             sending = false, uncertain = $4 <> 'accepted' AND (uncertain OR $7)
         WHERE organization = $1 AND id = $2 AND attempts = $3")
        .bind(&message.organization).bind(message.id).bind(message.attempts).bind(result.state).bind(&result.code)
        .bind(result.pause.as_secs_f64()).bind(result.uncertain).execute(db).await?;
    Ok(true)
}

/// Send due messages until the plugin stops. A failure here never stops the plugin.
pub async fn work(app: Arc<App>) {
    loop {
        match step(&app.db, &app.services).await {
            Ok(true) => continue,
            Ok(false) => {}
            Err(_) => eprintln!("WARNING sending failed: the database is unavailable"),
        }
        tokio::time::sleep(IDLE).await;
    }
}

/// The state of a grant now. A grant for anything else than this provider and destination counts as unknown:
/// the ID came from a page, and an ID alone says nothing about what the grant is for.
async fn grant_state(services: &Services, grant: Uuid, provider: &str, destination: &str)
    -> Result<(sdk::State, Option<String>), ServiceError>
{
    let states = services.grant_states(&[&grant.to_string()]).await?;
    Ok(states.grants.into_iter().next().and_then(|found| {
        let target = found.target?;
        // Every grant has the direction "call". Compare target.directions too if your plugin needs "return".
        (target.consumer == plugin::PLUGIN && target.provider == provider && target.interface == INTERFACE
            && target.major == MAJOR && target.destination_id == destination).then_some((found.state, found.reason))
    }).unwrap_or((sdk::State::Unknown, Some("GRANT_UNKNOWN".into()))))
}

fn name(state: sdk::State) -> &'static str {
    match state {
        sdk::State::Requested => "requested",
        sdk::State::Valid => "valid",
        sdk::State::Paused => "paused",
        sdk::State::Withdrawn => "withdrawn",
        sdk::State::Unknown => "unknown",
    }
}

#[derive(Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
struct Listed {
    id: Uuid,
    #[serde(rename = "text")]
    body: String,
    state: String,
    code: Option<String>,
    attempts: i32,
    #[serde(rename = "mayHaveArrived")]
    uncertain: bool,
}

/// The organization's connection, with the state of its grant now, the messages that wait for a
/// person (the oldest first), and the newest others.
pub async fn overview(State(app): State<Arc<App>>, headers: HeaderMap) -> Result<Json<Value>, Fault> {
    let member = auth::member(&app.authorization, &headers).await?;
    let chosen: Option<(Uuid, String, String)> = sqlx::query_as(
        "SELECT grant_id, provider, destination FROM connection WHERE organization = $1")
        .bind(&member.organization).fetch_optional(&app.db).await?;
    let mut connection = Value::Null;
    if let Some((grant, provider, destination)) = chosen {
        let (state, reason) = match grant_state(&app.services, grant, &provider, &destination).await {
            Ok((state, reason)) => (Some(name(state)), reason),
            Err(error) => (None, Some(error.code)), // Says nothing about the grant.
        };
        connection = json!({"provider": provider, "destination": destination, "state": state, "reason": reason});
    }
    let messages: Vec<Listed> = sqlx::query_as(
        "(SELECT id, body, state, code, attempts, uncertain FROM outbox WHERE organization = $1 AND state = 'held'
              ORDER BY created_at, id LIMIT 100)
         UNION ALL
         (SELECT id, body, state, code, attempts, uncertain FROM outbox WHERE organization = $1 AND state <> 'held'
              ORDER BY created_at DESC, id LIMIT 20)")
        .bind(&member.organization).fetch_all(&app.db).await?;
    Ok(Json(json!({"connection": connection, "messages": messages})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Choice {
    grant_id: Uuid,
    provider: String,
    destination: String,
}

/// Remember which grant the organization uses. The grant is the authority; this is only the choice, and it decides
/// which application receives the organization's new messages. In your plugin, give it its own route and permission if
/// not every member may choose (skill add-permission).
pub async fn connect(State(app): State<Arc<App>>, headers: HeaderMap, body: Bytes) -> Result<Json<Value>, Fault> {
    let member = auth::member(&app.authorization, &headers).await?;
    let choice: Choice = serde_json::from_slice(&body).map_err(|_| Fault::Invalid)?;
    if ![&choice.provider, &choice.destination].iter()
        .all(|value| (1..=128).contains(&value.len()) && value.bytes().all(|b| matches!(b, b' '..=b'~')))
    { return Err(Fault::Invalid); }
    let (state, reason) = grant_state(&app.services, choice.grant_id, &choice.provider, &choice.destination).await
        .map_err(|error| {
            eprintln!("WARNING the state of a grant is unavailable: {:?} {}", error.kind, error.code);
            Fault::Unavailable
        })?;
    if matches!(state, sdk::State::Unknown | sdk::State::Withdrawn) { return Err(Fault::Invalid); }
    sqlx::query(
        "INSERT INTO connection (organization, grant_id, provider, destination) VALUES ($1, $2, $3, $4)
         ON CONFLICT (organization) DO UPDATE SET grant_id = EXCLUDED.grant_id, provider = EXCLUDED.provider,
             destination = EXCLUDED.destination")
        .bind(&member.organization).bind(choice.grant_id).bind(&choice.provider).bind(&choice.destination)
        .execute(&app.db).await?;
    Ok(Json(json!({"provider": choice.provider, "destination": choice.destination, "state": name(state), "reason": reason})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Draft { text: String }

/// Store one message for sending. The page chooses the ID, so repeating the request sends nothing twice.
pub async fn submit(State(app): State<Arc<App>>, headers: HeaderMap, Path(message): Path<String>, body: Bytes)
    -> Result<Json<Value>, Fault>
{
    let member = auth::member(&app.authorization, &headers).await?;
    let message: Uuid = message.parse().map_err(|_| Fault::Invalid)?;
    let draft: Draft = serde_json::from_slice(&body).map_err(|_| Fault::Invalid)?;
    let text = validate(&draft.text)?;
    // The message keeps the grant of this moment. A later choice never redirects a waiting message.
    sqlx::query(
        "INSERT INTO outbox (organization, id, grant_id, body)
         SELECT organization, $2, grant_id, $3 FROM connection WHERE organization = $1
         ON CONFLICT (organization, id) DO NOTHING")
        .bind(&member.organization).bind(message).bind(text).execute(&app.db).await?;
    let stored: Option<(String, String)> = sqlx::query_as("SELECT body, state FROM outbox WHERE organization = $1 AND id = $2")
        .bind(&member.organization).bind(message).fetch_optional(&app.db).await?;
    match stored {
        Some((body, state)) if body == text => Ok(Json(json!({"id": message, "state": state}))),
        _ => Err(Fault::Invalid), // No connection yet, or the ID was used for another text.
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Decision { state: String }

/// What a person decides about a held message: try it again, or give it up. Trying again keeps the grant and the
/// deliveryId, so it has one effect also when an earlier attempt arrived after all.
pub async fn decide(State(app): State<Arc<App>>, headers: HeaderMap, Path(message): Path<String>, body: Bytes)
    -> Result<Json<Value>, Fault>
{
    let member = auth::member(&app.authorization, &headers).await?;
    let message: Uuid = message.parse().map_err(|_| Fault::Invalid)?;
    let wanted: Decision = serde_json::from_slice(&body).map_err(|_| Fault::Invalid)?;
    if !matches!(wanted.state.as_str(), "queued" | "discarded") { return Err(Fault::Invalid); }
    let changed: Option<String> = sqlx::query_scalar(
        "UPDATE outbox SET state = $3, due_at = clock_timestamp(), try_until = clock_timestamp() + interval '7 days'
         WHERE organization = $1 AND id = $2 AND state = 'held' RETURNING state")
        .bind(&member.organization).bind(message).bind(&wanted.state).fetch_optional(&app.db).await?;
    changed.map(|state| Json(json!({"id": message, "state": state}))).ok_or(Fault::Invalid)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message() -> Message {
        Message {
            organization: "org-a".into(), id: Uuid::from_u128(1), grant_id: Uuid::from_u128(2), body: "Hello".into(),
            created_at: "2026-01-02T00:00:00Z".parse().unwrap(), attempts: 1,
        }
    }

    fn answer(status: u16, body: &str) -> Result<Answer, ServiceError> {
        Ok(Answer { status, body: body.into(), content_type: None, content_range: None, retry_after: None })
    }

    fn error(kind: Kind, code: &str) -> Result<Answer, ServiceError> {
        Err(ServiceError { kind, code: code.into(), retry_after: None })
    }

    #[test]
    fn every_attempt_sends_the_same_delivery() {
        assert_eq!(delivery(&message()), delivery(&Message { attempts: 9, ..message() }));
        let value: Value = serde_json::from_slice(&delivery(&message())).unwrap();
        assert_eq!(value["deliveryId"], message().id.to_string());
        assert_eq!(value["contentDigest"], "185f8db32271fe25f561a6fc938b2e264306ec304eda518007d1764826381969");
        assert_eq!(value["receivedAt"], "2026-01-02T00:00:00Z");
    }

    #[test]
    fn every_answer_has_a_state() {
        let receipt = |id: Uuid, disposition: &str| answer(200, &json!({"deliveryId": id, "disposition": disposition}).to_string());
        for (result, state, code) in [
            (receipt(message().id, "accepted"), "accepted", None),
            (receipt(message().id, "already-accepted"), "accepted", None),
            (receipt(Uuid::from_u128(9), "accepted"), "queued", Some("UNEXPECTED_ANSWER")),
            (answer(200, "not json"), "queued", Some("UNEXPECTED_ANSWER")),
            (answer(503, r#"{"code": "RECEIVER_BUSY"}"#), "queued", Some("RECEIVER_BUSY")),
            (answer(404, r#"{"code": "DESTINATION_GONE"}"#), "held", Some("DESTINATION_GONE")),
            (answer(409, r#"{"code": "DELIVERY_CONFLICT"}"#), "failed", Some("DELIVERY_CONFLICT")),
            (answer(422, r#"{"code": "MESSAGE_REJECTED"}"#), "failed", Some("MESSAGE_REJECTED")),
            (error(Kind::Retry, "CALL_LIMIT"), "queued", Some("CALL_LIMIT")),
            (error(Kind::Unavailable, "PROVIDER_INACTIVE"), "queued", Some("PROVIDER_INACTIVE")),
            (error(Kind::Unknown, "OUTCOME_UNKNOWN"), "queued", Some("OUTCOME_UNKNOWN")),
            (error(Kind::Refused, "NOT_CONFIRMED"), "queued", Some("NOT_CONFIRMED")),
            (error(Kind::Refused, "GRANT_WITHDRAWN"), "held", Some("GRANT_WITHDRAWN")),
        ] {
            let found = concluded(&message(), result);
            assert_eq!((found.state, found.code.as_deref()), (state, code));
            assert_eq!(found.uncertain, matches!(code, Some("OUTCOME_UNKNOWN" | "UNEXPECTED_ANSWER")));
        }
    }

    #[test]
    fn the_provider_can_ask_for_a_longer_pause() {
        for (header, value, seconds) in [
            (Some("30"), json!(null), 30), (Some("30"), json!({"retryAfterSeconds": 60}), 60), (None, json!({}), 0),
            (Some("x"), json!({"retryAfterSeconds": "60"}), 0), (Some("999999999"), json!({}), 86_400),
        ] {
            assert_eq!(asked_pause(header, &value), Duration::from_secs(seconds));
        }
        let busy = concluded(&message(), answer(503, r#"{"code": "RECEIVER_BUSY", "retryAfterSeconds": 600}"#));
        assert_eq!(busy.pause, Duration::from_secs(600));
    }

    #[test]
    fn a_code_from_outside_is_bounded() {
        for value in [json!({"code": "X".repeat(65)}), json!({"code": format!("A{}", char::from(0))}), json!({"code": ""}), json!([])] {
            assert_eq!(outcome(message().id, 503, &value), ("queued", Some("UNEXPECTED_ANSWER".into())));
        }
    }
}
