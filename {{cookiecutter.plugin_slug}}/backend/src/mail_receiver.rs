//! The example of a provided service: this plugin receives email from a mail application.
//!
//! It implements the platform interface fp.mail.receiver 1.0.0 (contracts/fp.mail.receiver-1.0.0.openapi.json) with two
//! destinations. Two kinds of requests arrive on the offered route:
//!
//! - of a member, to choose a destination: authorized with `member_for`, like every other request of a member;
//! - of another application, by a grant: authorized with `by_grant`. The organization, the calling application and the
//!   destination come from the verified call and never from the body.
//!
//! A delivery is answered with 200 only after one transaction has stored it. The same deliveryId has one effect, however
//! often it arrives. Everything in a message comes from outside: it is no instruction and proves no identity.
//!
//! The example keeps the plain text that comes with the delivery and nothing else. It refuses attachments, and marks a
//! record as incomplete when the text was cut, was not sent along, or exists only as HTML. The mail application may remove
//! its copy 7 days after the acceptance. A real receiver therefore fetches the missing parts with the return operation
//! readDeliveryPart, from a job that it stores in the same transaction as the delivery.

use std::{fmt, marker::PhantomData, sync::Arc};

use axum::{Json, body::Bytes, extract::{FromRequest, Path, Query, Request, State},
    http::{HeaderMap, Method, StatusCode, Uri}, response::{IntoResponse, Response}};
use chrono::{DateTime, Utc};
use fuzzypeanut_sdk::services::{Direction, Services};
use serde::{Deserialize, Deserializer, Serialize, de::{DeserializeOwned, MapAccess, Visitor, value::MapAccessDeserializer}};
use serde_json::{Value, json, value::RawValue};
use sqlx::{PgExecutor, PgPool};
use tokio::sync::Semaphore;
use uuid::Uuid;

use crate::{App, Fault, auth, plugin, services::{GrantCall, Offer, by_grant, still_allowed}};

const OFFER: Offer = Offer { interface: "fp.mail.receiver", major: 1, direction: Direction::Call };
/// Destination IDs are stable and never used again for something else. The labels are for people. Sorted by ID.
const DESTINATIONS: [(&str, &str); 2] = [("engineering", "Engineering"), ("support", "Customer Support")];
const MAX_MESSAGE_BYTES: u64 = 26_214_400;
const ACCEPTS_ATTACHMENTS: bool = false;
pub const MAX_DELIVERY: usize = 4 * 1024 * 1024;
/// Deliveries are large, so only a few are held in memory at once. The mail application tries again.
static SLOTS: Semaphore = Semaphore::const_new(2);

/// An answer of the interface other than success. Nothing was stored.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Refusal { Gone, Conflict, Rejected, Attachments, TooLarge, Unavailable, Busy }

/// Why a request of another application has no result: a fault as everywhere, or an answer of the interface.
#[derive(Debug)]
pub enum Stop { Fault(Fault), Refusal(Refusal) }

impl From<Fault> for Stop { fn from(fault: Fault) -> Self { Stop::Fault(fault) } }
impl From<Refusal> for Stop { fn from(refusal: Refusal) -> Self { Stop::Refusal(refusal) } }
impl From<sqlx::Error> for Stop { fn from(error: sqlx::Error) -> Self { Stop::Fault(error.into()) } }

impl IntoResponse for Stop {
    fn into_response(self) -> Response {
        let refusal = match self { Stop::Fault(fault) => return fault.into_response(), Stop::Refusal(refusal) => refusal };
        let (status, code) = match refusal {
            Refusal::Gone => (StatusCode::NOT_FOUND, "DESTINATION_GONE"),
            Refusal::Conflict => (StatusCode::CONFLICT, "DELIVERY_CONFLICT"),
            Refusal::Rejected => (StatusCode::UNPROCESSABLE_ENTITY, "MESSAGE_REJECTED"),
            Refusal::Attachments => (StatusCode::UNPROCESSABLE_ENTITY, "ATTACHMENTS_REJECTED"),
            Refusal::TooLarge => (StatusCode::UNPROCESSABLE_ENTITY, "MESSAGE_TOO_LARGE"),
            Refusal::Unavailable => (StatusCode::SERVICE_UNAVAILABLE, "DESTINATION_UNAVAILABLE"),
            Refusal::Busy => (StatusCode::SERVICE_UNAVAILABLE, "RECEIVER_BUSY"),
        };
        (status, Json(json!({"code": code}))).into_response()
    }
}

/// Text that PostgreSQL can store: JSON allows NUL and halves of surrogate pairs.
#[derive(Default)]
struct Text(String);

impl<'de> Deserialize<'de> for Text {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Clean;
        impl Visitor<'_> for Clean {
            type Value = Text;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result { f.write_str("text") }
            fn visit_bytes<E>(self, value: &[u8]) -> Result<Text, E> {
                Ok(Text(String::from_utf8_lossy(value).replace(char::from(0), "")))
            }
        }
        // As a string, half of a surrogate pair would be an error.
        deserializer.deserialize_bytes(Clean)
    }
}

/// A JSON object. Without this, serde would also read a struct from an array.
#[derive(Default)]
struct Object<T>(T);

impl<'de, T: DeserializeOwned> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Fields<T>(PhantomData<T>);
        impl<'de, T: DeserializeOwned> Visitor<'de> for Fields<T> {
            type Value = Object<T>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result { f.write_str("an object") }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Object<T>, A::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(Object)
            }
        }
        deserializer.deserialize_map(Fields(PhantomData))
    }
}

/// The fields this plugin uses. Unknown fields are ignored, because either side may be newer.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Message {
    delivery_id: Uuid,
    content_digest: String,
    message_id: String,
    route_id: Uuid,
    test: bool,
    received_at: String,
    /// Unread, because an unusable hint must not refuse the message.
    #[serde(default)]
    correlation: Option<Box<RawValue>>,
    headers: Object<Headers>,
    #[serde(default)]
    text: Object<Part>,
    #[serde(default)]
    html: Object<Part>,
    attachments: Vec<Object<Attachment>>,
}

/// Every header can be missing, also From.
#[derive(Deserialize)]
struct Headers {
    #[serde(default)]
    from: Vec<Object<Address>>,
    #[serde(default)]
    subject: Text,
}

#[derive(Deserialize)]
struct Address { address: Text }

#[derive(Default, Deserialize)]
struct Part {
    #[serde(default)]
    value: Text,
    #[serde(default)]
    bytes: u64,
    #[serde(default)]
    truncated: bool,
}

#[derive(Deserialize)]
struct Attachment { size: u64 }

#[derive(Debug)]
struct Delivery {
    id: Uuid,
    /// What makes a repeat the same delivery: contentDigest, messageId, routeId and test. Every other field may differ.
    identity: (String, String, Uuid, bool),
    received_at: DateTime<Utc>,
    correlation: Option<String>,
    sender: String,
    subject: String,
    text: String,
    incomplete: bool,
    size: u64,
    attachments: usize,
}

fn named(value: &str, longest: usize) -> bool {
    (1..=longest).contains(&value.len())
        && value.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
}

fn parse(data: &[u8]) -> Result<Delivery, Refusal> {
    let text = std::str::from_utf8(data).map_err(|_| Refusal::Rejected)?;
    let Object(value): Object<Message> = serde_json::from_str(text).map_err(|_| Refusal::Rejected)?;
    let (Object(headers), Object(text), Object(html)) = (value.headers, value.text, value.html);
    let digest = value.content_digest;
    if digest.len() != 64 || !digest.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) || !named(&value.message_id, 128) {
        return Err(Refusal::Rejected);
    }
    let received_at = DateTime::parse_from_rfc3339(&value.received_at).map_err(|_| Refusal::Rejected)?.to_utc();
    let missing = text.value.0.is_empty() && (text.bytes > 0 || html.bytes > 0);
    let size = value.attachments.iter().map(|item| item.0.size)
        .fold(text.bytes.saturating_add(html.bytes), u64::saturating_add);
    Ok(Delivery {
        id: value.delivery_id,
        identity: (digest, value.message_id, value.route_id, value.test),
        received_at,
        // Only a hint: one that cannot be used is left out and is no reason to refuse the message.
        correlation: value.correlation.and_then(|hint| serde_json::from_str::<String>(hint.get()).ok())
            .filter(|hint| named(hint, 200)),
        sender: headers.from.into_iter().next().map(|from| from.0.address.0).unwrap_or_default(),
        subject: headers.subject.0,
        incomplete: text.truncated || missing,
        text: text.value.0,
        size,
        attachments: value.attachments.len(),
    })
}

fn label(destination: &str) -> Option<&'static str> {
    DESTINATIONS.iter().find(|(id, _)| *id == destination).map(|(_, label)| *label)
}

/// Whether the organization accepts mail from other applications here. Open until a member closes it.
async fn is_open(db: impl PgExecutor<'_>, organization: &str, destination: &str) -> Result<bool, sqlx::Error> {
    let open: Option<bool> = sqlx::query_scalar("SELECT open FROM mail_destination WHERE organization = $1 AND destination = $2")
        .bind(organization).bind(destination).fetch_optional(db).await?;
    Ok(open.unwrap_or(true))
}

async fn state(db: &PgPool, organization: &str, destination: &str) -> Result<Value, sqlx::Error> {
    let limits = json!({"maxMessageBytes": MAX_MESSAGE_BYTES, "acceptsAttachments": ACCEPTS_ATTACHMENTS});
    Ok(if is_open(db, organization, destination).await? {
        json!({"availability": "available", "limits": limits})
    } else {
        json!({"availability": "unavailable", "code": "CLOSED", "limits": limits})
    })
}

async fn described(db: &PgPool, organization: &str, destination: &str) -> Result<Value, Fault> {
    let label = label(destination).ok_or(Fault::NotFound)?;
    let mut value = state(db, organization, destination).await?;
    value["destinationId"] = destination.into();
    value["label"] = label.into();
    Ok(value)
}

/// Store one delivery and its record in one transaction, once.
async fn receive(services: &Services, db: &PgPool, call: &GrantCall, delivery: &Delivery) -> Result<Value, Stop> {
    let receipt = |disposition: &str, record: Uuid|
        json!({"deliveryId": delivery.id, "disposition": disposition, "reference": record});
    let mut transaction = db.begin().await?;
    // Two requests with the same deliveryId wait for each other here.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(json!([call.organization, call.caller, delivery.id]).to_string()).execute(&mut *transaction).await?;
    let known: Option<(String, String, Uuid, bool, Uuid)> = sqlx::query_as(
        "SELECT content_digest, message, route, test, record FROM mail_delivery
         WHERE organization = $1 AND caller = $2 AND delivery = $3")
        .bind(&call.organization).bind(&call.caller).bind(delivery.id).fetch_optional(&mut *transaction).await?;
    if let Some((digest, message, route, test, record)) = known {
        if (digest, message, route, test) != delivery.identity { return Err(Refusal::Conflict.into()); }
        return Ok(receipt("already-accepted", record));
    }
    if label(&call.destination).is_none() { return Err(Refusal::Gone.into()); }
    // Closing the destination waits for this delivery, so nothing is stored after it was closed.
    sqlx::query("SELECT pg_advisory_xact_lock_shared(hashtextextended($1, 0))")
        .bind(json!([call.organization, call.destination]).to_string()).execute(&mut *transaction).await?;
    if !is_open(&mut *transaction, &call.organization, &call.destination).await? { return Err(Refusal::Unavailable.into()); }
    if delivery.attachments > 0 && !ACCEPTS_ATTACHMENTS { return Err(Refusal::Attachments.into()); }
    if delivery.size > MAX_MESSAGE_BYTES { return Err(Refusal::TooLarge.into()); }
    let (digest, message, route, test) = &delivery.identity;
    // The correlation is a hint that a stranger can influence. It may only join records of the same application,
    // route and destination, and joining gives the sender no right.
    let joined: Option<Uuid> = sqlx::query_scalar(
        "SELECT d.record FROM mail_delivery d JOIN mail_record r ON r.organization = d.organization AND r.id = d.record
         WHERE d.organization = $1 AND d.caller = $2 AND d.route = $3 AND d.message = $4
           AND r.destination = $5 AND d.test = $6 ORDER BY d.stored_at LIMIT 1")
        .bind(&call.organization).bind(&call.caller).bind(route).bind(&delivery.correlation).bind(&call.destination)
        .bind(test).fetch_optional(&mut *transaction).await?;
    let record = match joined {
        Some(record) => record,
        None => sqlx::query_scalar(
            "INSERT INTO mail_record (organization, id, destination, test, subject)
             VALUES ($1, gen_random_uuid(), $2, $3, $4) RETURNING id")
            .bind(&call.organization).bind(&call.destination).bind(test).bind(&delivery.subject)
            .fetch_one(&mut *transaction).await?,
    };
    sqlx::query(
        "INSERT INTO mail_delivery (organization, caller, delivery, content_digest, message, route, test, record,
                                    sender, subject, body, incomplete, received_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)")
        .bind(&call.organization).bind(&call.caller).bind(delivery.id).bind(digest).bind(message).bind(route).bind(test)
        .bind(record).bind(&delivery.sender).bind(&delivery.subject).bind(&delivery.text).bind(delivery.incomplete)
        .bind(delivery.received_at).execute(&mut *transaction).await?;
    // The last step before the commit: a grant that ended meanwhile must leave nothing behind.
    if !still_allowed(services, call).await? { return Err(Refusal::Unavailable.into()); }
    transaction.commit().await?;
    Ok(receipt("accepted", record))
}

async fn calling(app: &App, headers: &HeaderMap, method: &Method, uri: &Uri, operation: &str, data: &[u8])
    -> Result<GrantCall, Fault>
{
    let operation = match uri.query() { Some(query) => format!("{operation}?{query}"), None => operation.to_owned() };
    by_grant(&app.services, headers, method, &operation, data, &OFFER).await
}

/// For a member: the destinations that this member may open to a mail application.
pub async fn destinations(State(app): State<Arc<App>>, headers: HeaderMap, Query(query): Query<Vec<(String, String)>>)
    -> Result<Json<Value>, Fault>
{
    let member = auth::member_for(&app.authorization, &headers, plugin::RECEIVER_ROUTE, plugin::PERMISSION).await?;
    let (after, limit) = page(&query)?;
    let names: Vec<&str> = DESTINATIONS.iter().map(|(id, _)| *id).filter(|id| *id > after).collect();
    let mut items = Vec::new();
    for name in names.iter().take(limit) { items.push(described(&app.db, &member.organization, name).await?); }
    let mut value = json!({"items": items});
    if names.len() > limit { value["next"] = names[limit - 1].into(); }
    Ok(Json(value))
}

/// The ID after which the page begins, and its size.
fn page(query: &[(String, String)]) -> Result<(&str, usize), Fault> {
    let given = |name: &str| query.iter().rev().find(|(key, _)| key == name).map(|(_, value)| value.as_str());
    let (after, limit) = (given("after").unwrap_or(""), given("limit").unwrap_or("50"));
    let size = limit.parse::<usize>().ok().filter(|size| (1..=100).contains(size) && size.to_string() == limit)
        .ok_or(Fault::Invalid)?;
    if after.is_empty() || named(after, 128) { Ok((after, size)) } else { Err(Fault::Invalid) }
}

pub async fn destination(State(app): State<Arc<App>>, headers: HeaderMap, Path(name): Path<String>) -> Result<Json<Value>, Fault> {
    let member = auth::member_for(&app.authorization, &headers, plugin::RECEIVER_ROUTE, plugin::PERMISSION).await?;
    Ok(Json(described(&app.db, &member.organization, &name).await?))
}

/// For the mail application: the state of the destination of its grant.
pub async fn check(State(app): State<Arc<App>>, method: Method, uri: Uri, headers: HeaderMap, body: Bytes)
    -> Result<Json<Value>, Stop>
{
    let call = calling(&app, &headers, &method, &uri, "/destination", &body).await?;
    if label(&call.destination).is_none() { return Err(Refusal::Gone.into()); }
    Ok(Json(state(&app.db, &call.organization, &call.destination).await?))
}

/// For the mail application: one message.
pub async fn deliver(State(app): State<Arc<App>>, request: Request) -> Result<Json<Value>, Stop> {
    let _slot = SLOTS.try_acquire().map_err(|_| Refusal::Busy)?;
    let (method, uri, headers) = (request.method().clone(), request.uri().clone(), request.headers().clone());
    // The token covers the digest of the body, so the body is read first, within its limit, and used only after.
    let data = Bytes::from_request(request, &()).await.map_err(|error|
        if error.status() == StatusCode::PAYLOAD_TOO_LARGE { Fault::TooLarge } else { Fault::Invalid })?;
    let call = calling(&app, &headers, &method, &uri, "/deliveries", &data).await?;
    Ok(Json(receive(&app.services, &app.db, &call, &parse(&data)?).await?))
}

#[derive(Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
struct Record {
    id: Uuid,
    destination: String,
    test: bool,
    subject: String,
    sender: String,
    messages: i64,
    incomplete: bool,
    created_at: DateTime<Utc>,
}

/// For a member, on this plugin's own route: the newest records of the organization.
/// Here every member who may use the plugin sees sender and subject of all mail that arrived for the organization. In
/// your plugin, show a record only to people who may read that destination.
pub async fn records(State(app): State<Arc<App>>, headers: HeaderMap) -> Result<Json<Value>, Fault> {
    let member = auth::member(&app.authorization, &headers).await?;
    let records: Vec<Record> = sqlx::query_as(
        "SELECT r.id, r.destination, r.test, r.subject, r.created_at, count(*) AS messages,
                bool_or(d.incomplete) AS incomplete,
                (array_agg(d.sender ORDER BY d.stored_at))[1] AS sender
         FROM mail_record r JOIN mail_delivery d ON d.organization = r.organization AND d.record = r.id
         WHERE r.organization = $1 GROUP BY r.organization, r.id ORDER BY r.created_at DESC, r.id LIMIT 50")
        .bind(&member.organization).fetch_all(&app.db).await?;
    Ok(Json(json!({"records": records})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Setting { open: bool }

/// For a member, on this plugin's own route: open or close a destination for other applications.
/// Here every member who may use the plugin can do this for the whole organization. In your plugin, give it its own
/// route and permission if not every member may decide (skill add-permission).
pub async fn set_open(State(app): State<Arc<App>>, headers: HeaderMap, Path(name): Path<String>, body: Bytes)
    -> Result<Json<Value>, Fault>
{
    let member = auth::member(&app.authorization, &headers).await?;
    let setting: Setting = serde_json::from_slice(&body).map_err(|_| Fault::Invalid)?;
    if label(&name).is_none() { return Err(Fault::NotFound); }
    let mut transaction = app.db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(json!([member.organization, name]).to_string()).execute(&mut *transaction).await?;
    sqlx::query(
        "INSERT INTO mail_destination (organization, destination, open) VALUES ($1, $2, $3)
         ON CONFLICT (organization, destination) DO UPDATE SET open = EXCLUDED.open")
        .bind(&member.organization).bind(&name).bind(setting.open).execute(&mut *transaction).await?;
    transaction.commit().await?;
    Ok(Json(described(&app.db, &member.organization, &name).await?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(changes: Value) -> Result<Delivery, Refusal> { parse(read_text(changes).as_bytes()) }

    fn read_text(changes: Value) -> String {
        let mut value = json!({
            "deliveryId": Uuid::from_u128(1), "contentDigest": "a".repeat(64), "messageId": "m1", "routeId": Uuid::from_u128(2),
            "routeRevision": 1, "receivedAt": "2026-01-02T03:04:05Z", "test": false, "hops": 0,
            "envelope": {"routedAddress": "support@example.test"}, "headers": {}, "attachmentsOmitted": false,
            "security": {"senderVerified": false, "checks": []}, "attachments": [],
        });
        for (name, change) in changes.as_object().unwrap() { value[name] = change.clone(); }
        value.to_string()
    }

    #[test]
    fn every_header_and_the_text_can_be_missing() {
        let delivery = read(json!({})).unwrap();
        assert_eq!((delivery.sender.as_str(), delivery.subject.as_str(), delivery.text.as_str(), delivery.size), ("", "", "", 0));
    }

    #[test]
    fn unknown_fields_are_ignored() {
        assert_eq!(read(json!({"later": {"a": 1}})).unwrap().identity, read(json!({})).unwrap().identity);
    }

    #[test]
    fn the_size_counts_text_html_and_attachments() {
        let attachment = json!({"attachmentId": "a1", "mediaType": "text/plain", "size": 5, "sha256": "0".repeat(64), "scanned": false});
        let delivery = read(json!({"text": {"value": "ab", "bytes": 2}, "html": {"bytes": 3}, "attachments": [attachment]})).unwrap();
        assert_eq!((delivery.size, delivery.attachments), (10, 1));
        assert_eq!(read(json!({"text": {"bytes": u64::MAX}, "html": {"bytes": 3}})).unwrap().size, u64::MAX);
    }

    #[test]
    fn refuses_what_the_contract_does_not_allow() {
        for changes in [
            json!({"deliveryId": "x"}), json!({"contentDigest": "A".repeat(64)}), json!({"contentDigest": 1}), json!({"messageId": "a b"}),
            json!({"test": "false"}), json!({"receivedAt": "2026-01-02T03:04:05"}), json!({"receivedAt": 1}), json!({"attachments": null}),
            json!({"text": {"value": 1}}), json!({"text": {"bytes": -1}}), json!({"headers": []}), json!({"text": []}), json!({"text": null}),
            json!({"headers": {"from": [["a@example.test"]]}}), json!({"attachments": [[5]]}),
        ] {
            assert_eq!(read(changes.clone()).err(), Some(Refusal::Rejected), "{changes}");
        }
        for data in [&b""[..], b"[]", b"1", b"\xff", &b"[".repeat(100_000)] { assert_eq!(parse(data).err(), Some(Refusal::Rejected)); }
    }

    #[test]
    fn a_correlation_is_only_a_hint() {
        assert_eq!(read(json!({"correlation": "c".repeat(200)})).unwrap().correlation, Some("c".repeat(200)));
        for unusable in [json!("c".repeat(201)), json!(""), json!("a b"), json!(1), json!(null)] {
            assert_eq!(read(json!({"correlation": unusable})).unwrap().correlation, None);
        }
        // Half of a surrogate pair, as a JSON escape.
        let data = read_text(json!({"correlation": "HINT"})).replace("HINT", r"\ud800");
        assert_eq!(parse(data.as_bytes()).unwrap().correlation, None);
    }

    #[test]
    fn missing_content_is_marked() {
        for (changes, incomplete) in [
            (json!({}), false),
            (json!({"text": {"value": "ab", "bytes": 2}, "html": {"bytes": 9}}), false),
            (json!({"text": {"value": "ab", "bytes": 9, "truncated": true}}), true),
            (json!({"text": {"bytes": 9}}), true),
            (json!({"html": {"value": "<p>ab</p>", "bytes": 9}}), true),
        ] {
            assert_eq!(read(changes.clone()).unwrap().incomplete, incomplete, "{changes}");
        }
    }

    #[test]
    fn every_form_of_an_rfc_3339_time_is_accepted() {
        for text in ["2026-01-02t03:04:05z", "2016-12-31T23:59:60Z", "2016-12-31T23:59:60.5+00:00", "2026-01-02T03:04:05.123Z"] {
            assert!(read(json!({"receivedAt": text})).is_ok(), "{text}");
        }
    }

    #[test]
    fn text_that_postgresql_cannot_store_is_cleaned() {
        // NUL, half of a surrogate pair, and a whole pair, as JSON escapes.
        let data = json!({
            "deliveryId": Uuid::from_u128(1), "contentDigest": "a".repeat(64), "messageId": "m1", "routeId": Uuid::from_u128(2),
            "receivedAt": "2026-01-02T03:04:05Z", "test": false, "headers": {"subject": "SUBJECT"}, "attachments": [],
        }).to_string().replace("SUBJECT", r"a\u0000\ud800b\ud83d\ude00");
        let subject = parse(data.as_bytes()).unwrap().subject;
        assert!(subject.starts_with('a') && subject.ends_with("b\u{1f600}") && !subject.contains(char::from(0)), "{subject:?}");
    }

    #[test]
    fn a_page_has_1_to_100_destinations() {
        let query = |name: &str, value: &str| vec![(name.to_owned(), value.to_owned())];
        assert_eq!(page(&[]).unwrap(), ("", 50));
        assert_eq!(page(&query("limit", "100")).unwrap(), ("", 100));
        assert_eq!(page(&query("after", "support")).unwrap(), ("support", 50));
        for (name, value) in [("limit", "0"), ("limit", "101"), ("limit", "+5"), ("limit", "05"), ("limit", "x"), ("after", "a b")] {
            assert!(page(&query(name, value)).is_err(), "{name}={value}");
        }
    }
}
