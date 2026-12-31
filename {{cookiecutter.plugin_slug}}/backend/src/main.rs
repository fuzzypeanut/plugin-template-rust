//! {{ cookiecutter.plugin_name }}: a FuzzyPeanut plugin workload.
//!
//! Runtime contract (see AGENTS.md, "Workload runtime contract"):
//! - The deployment controller mounts a read-only credential bundle at /run/fp/workload:
//!   tls.crt, tls.key, gateway-ca.crt, readiness.pk8 and application.json.
//! - The workload serves HTTPS on port 8080 and requires a client certificate issued by
//!   gateway-ca.crt. Only the Gateway and the controller can reach it.
//! - GET /health reports liveness; POST /.well-known/fp/readiness answers the controller's
//!   readiness challenge with a short-lived proof signed by readiness.pk8.
//! - `fp-plugin-api migrate` applies migrations using the migration role, whose connection
//!   URL is in the file named by FP_DATABASE_URL_FILE. The server itself uses the runtime role.

mod auth;
mod greeting;
{%- if cookiecutter.example == "provides-service" %}
mod mail_receiver;
{%- elif cookiecutter.example == "uses-service" %}
mod outbox;
{%- endif %}
mod plugin;
mod pool;
{%- if cookiecutter.example == "provides-service" %}
mod services;
{%- endif %}

use std::{fs, net::SocketAddr, path::Path, sync::Arc};

use anyhow::{Context, Result, ensure};
use axum::{Json, Router, extract::{DefaultBodyLimit, State}, http::StatusCode,
    response::{IntoResponse, Response}, routing::{get, post{% if cookiecutter.example != "none" %}, put{% endif %}}};
use axum_server::tls_rustls::RustlsConfig;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use fuzzypeanut_sdk::{% if cookiecutter.example == "none" %}Client{% else %}{Client, services::Services}{% endif %};
use ring::signature::Ed25519KeyPair;
use rustls::{RootCertStore, ServerConfig, pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
    server::WebPkiClientVerifier};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgPool, postgres::{PgConnectOptions, PgPoolOptions, PgSslMode}};
use uuid::Uuid;

const BUNDLE: &str = "/run/fp/workload";

/// application.json, written by the deployment controller when it enrolls this exact workload.
/// Its members are camelCase (`databaseUrl`, `authorizationOrigin`, `workloadIdentity`).
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Config {
    database_url: String,
    authorization_origin: String,
    workload_identity: String,
    /// Where this workload calls other applications. The controller adds it when the plugin takes part in calls
    /// between applications, which a use with `providers` in plugin.json is enough for.
    #[allow(dead_code)] // The SDK reads it.
    services: Option<PrivateEndpoint>,
    /// For a service with `"audit": true` in plugin.json: the organization, and the key that writes to its audit log.
    #[allow(dead_code)]
    #[serde(default)]
    organization: String,
    #[allow(dead_code)]
    #[serde(default)]
    audit: AuditWriter,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PrivateEndpoint {
    #[allow(dead_code)]
    origin: String,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct AuditWriter {
    origin: String,
    issuer: String,
    key: String,
}

pub struct App {
    db: PgPool,
    authorization: Client,
    principal: String,
    readiness: Arc<Ed25519KeyPair>,
{%- if cookiecutter.example != "none" %}
    services: Services,
{%- endif %}
}

/// Every failure maps to one status and a stable code. Never put internal detail in a response.
#[derive(Debug)]
pub enum Fault {
    Invalid,
    Unauthorized,
    Forbidden,
{%- if cookiecutter.example == "provides-service" %}
    NotFound,
    TooLarge,
{%- endif %}
    Unavailable,
}

impl IntoResponse for Fault {
    fn into_response(self) -> Response {
        let (status, code) = match self {
            Fault::Invalid => (StatusCode::BAD_REQUEST, "INVALID_REQUEST"),
            Fault::Unauthorized => (StatusCode::UNAUTHORIZED, "UNAUTHENTICATED"),
            Fault::Forbidden => (StatusCode::FORBIDDEN, "FORBIDDEN"),
{%- if cookiecutter.example == "provides-service" %}
            Fault::NotFound => (StatusCode::NOT_FOUND, "NOT_FOUND"),
            Fault::TooLarge => (StatusCode::PAYLOAD_TOO_LARGE, "PAYLOAD_TOO_LARGE"),
{%- endif %}
            Fault::Unavailable => (StatusCode::SERVICE_UNAVAILABLE, "UNAVAILABLE"),
        };
        (status, Json(json!({"code": code}))).into_response()
    }
}

impl From<sqlx::Error> for Fault {
    fn from(_: sqlx::Error) -> Self { Fault::Unavailable }
}

async fn health(State(app): State<Arc<App>>) -> Result<StatusCode, Fault> {
    sqlx::query("SELECT 1 FROM greeting LIMIT 0").execute(&app.db).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Challenge {
    challenge: Uuid,
}

/// Answer the controller's challenge with an EdDSA proof bound to this workload identity.
/// Identity verifies it; the plugin is activated only after that succeeds.
async fn readiness(State(app): State<Arc<App>>, Json(challenge): Json<Challenge>) -> Result<Json<Value>, Fault> {
    health(State(app.clone())).await?;
    Ok(Json(json!({"proof": readiness_proof(&app.readiness, &app.principal, challenge.challenge,
        chrono::Utc::now().timestamp())?})))
}

fn readiness_proof(key: &Ed25519KeyPair, principal: &str, challenge: Uuid, now: i64) -> Result<String, Fault> {
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"EdDSA","typ":"JWT"}"#);
    let claims = serde_json::to_vec(&json!({
        "iss": principal, "sub": principal, "aud": "fp.identity", "iat": now, "nbf": now,
        "exp": now + 5, "jti": challenge, "scope": "identity:workload-readiness"
    })).map_err(|_| Fault::Unavailable)?;
    let message = format!("{header}.{}", URL_SAFE_NO_PAD.encode(claims));
    let signature = URL_SAFE_NO_PAD.encode(key.sign(message.as_bytes()));
    Ok(format!("{message}.{signature}"))
}

fn router(app: Arc<App>) -> Router {
    Router::new()
        .route(&format!("{}/greeting", plugin::PREFIX), get(greeting::read).put(greeting::write))
{%- if cookiecutter.example == "provides-service" %}
        .route(&[plugin::PREFIX, "/mail-records"].concat(), get(mail_receiver::records))
        .route(&[plugin::PREFIX, "/mail-destinations/{destination}"].concat(), put(mail_receiver::set_open))
        // The offered route: the paths of contracts/fp.mail.receiver-1.0.0.openapi.json below its prefix.
        .route(&[plugin::PREFIX, "/mail-receiver/destinations"].concat(), get(mail_receiver::destinations))
        .route(&[plugin::PREFIX, "/mail-receiver/destinations/{destination}"].concat(), get(mail_receiver::destination))
        .route(&[plugin::PREFIX, "/mail-receiver/destination"].concat(), get(mail_receiver::check))
        .route(&[plugin::PREFIX, "/mail-receiver/deliveries"].concat(),
            post(mail_receiver::deliver).layer(DefaultBodyLimit::max(mail_receiver::MAX_DELIVERY)))
{%- elif cookiecutter.example == "uses-service" %}
        .route(&[plugin::PREFIX, "/outbox"].concat(), get(outbox::overview))
        .route(&[plugin::PREFIX, "/outbox/{message}"].concat(), put(outbox::submit))
        .route(&[plugin::PREFIX, "/outbox/{message}/state"].concat(), put(outbox::decide))
        .route(&[plugin::PREFIX, "/connection"].concat(), put(outbox::connect))
{%- endif %}
        .route("/health", get(health))
        .route("/.well-known/fp/readiness", post(readiness))
        .layer(DefaultBodyLimit::max(16 * 1024))
        .with_state(app)
}

async fn migrate() -> Result<()> {
    let path = std::env::var("FP_DATABASE_URL_FILE").context("FP_DATABASE_URL_FILE is required")?;
    let options = fs::read_to_string(path)?.trim().parse::<PgConnectOptions>()?.ssl_mode(PgSslMode::VerifyFull);
    let db = PgPoolOptions::new().max_connections(1).connect_with(options).await?;
    sqlx::migrate!().run(&db).await?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    rustls::crypto::ring::default_provider().install_default()
        .map_err(|_| anyhow::anyhow!("TLS provider unavailable"))?;
    if std::env::args().nth(1).as_deref() == Some("migrate") {
        return migrate().await;
    }
    let bundle = Path::new(BUNDLE);
    let application = fs::read(bundle.join("application.json"))?;
    let config: Config = serde_json::from_slice(&application).context("invalid application.json")?;
    ensure!(config.workload_identity.starts_with("fp.workload."), "invalid workload identity");
    let ca_path = bundle.join("gateway-ca.crt");
    let options = config.database_url.parse::<PgConnectOptions>()?
        .ssl_mode(PgSslMode::VerifyFull).ssl_root_cert(&ca_path)
        // PostgreSQL ends a statement that runs or waits for too long, also when its request has already given up.
        // Migrations have no such limits, because a change of a large table can take longer.
        .options([("statement_timeout", "30s"), ("lock_timeout", "5s")]);
    let db = PgPoolOptions::new().max_connections(4)
        .after_release(|connection, _| Box::pin(pool::tidy(connection)))
        .connect_with(options).await?;
    let authorization = Client::new(&config.authorization_origin, &fs::read(&ca_path)?)
        .map_err(|_| anyhow::anyhow!("invalid Authorization configuration"))?;
    let readiness = Arc::new(Ed25519KeyPair::from_pkcs8_maybe_unchecked(&fs::read(bundle.join("readiness.pk8"))?)
        .map_err(|_| anyhow::anyhow!("invalid readiness key"))?);
{%- if cookiecutter.example != "none" %}
    let signer = readiness.clone();
    let services = Services::from_application(&serde_json::from_slice(&application)?, &fs::read(&ca_path)?,
        move |message| signer.sign(message).as_ref().to_vec())
        .map_err(|_| anyhow::anyhow!("invalid configuration for calls between applications"))?;
{%- endif %}

    let mut roots = RootCertStore::empty();
    for cert in CertificateDer::pem_file_iter(&ca_path)? { roots.add(cert?)?; }
    let clients = WebPkiClientVerifier::builder(Arc::new(roots)).build()?;
    let certs = CertificateDer::pem_file_iter(bundle.join("tls.crt"))?.collect::<Result<Vec<_>, _>>()?;
    let key = PrivateKeyDer::from_pem_file(bundle.join("tls.key"))?;
    let tls = ServerConfig::builder().with_client_cert_verifier(clients).with_single_cert(certs, key)?;

    let app = Arc::new(App { db, authorization, principal: config.workload_identity, readiness{% if cookiecutter.example != "none" %}, services{% endif %} });
{%- if cookiecutter.example == "uses-service" %}
    for _ in 0..outbox::WORKERS { tokio::spawn(outbox::work(app.clone())); }
{%- endif %}
    axum_server::bind_rustls(SocketAddr::from(([0, 0, 0, 0], 8080)), RustlsConfig::from_config(Arc::new(tls)))
        .serve(router(app).into_make_service()).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::{rand::SystemRandom, signature::{ED25519, KeyPair, UnparsedPublicKey}};

    #[test]
    fn readiness_proof_is_signed_and_bound_to_the_challenge() {
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        let key = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let challenge = Uuid::from_u128(7);
        let proof = readiness_proof(&key, "fp.workload.abc", challenge, 1000).unwrap();
        let (message, signature) = proof.rsplit_once('.').unwrap();
        UnparsedPublicKey::new(&ED25519, key.public_key().as_ref())
            .verify(message.as_bytes(), &URL_SAFE_NO_PAD.decode(signature).unwrap()).unwrap();
        let claims: Value = serde_json::from_slice(
            &URL_SAFE_NO_PAD.decode(message.split('.').nth(1).unwrap()).unwrap()).unwrap();
        assert_eq!(claims["jti"], challenge.to_string());
        assert_eq!(claims["iss"], "fp.workload.abc");
        assert_eq!(claims["aud"], "fp.identity");
        assert_eq!(claims["exp"], 1005);
    }

    #[test]
    fn config_accepts_the_services_entry_and_nothing_else_in_it() {
        let read = |services: Value| serde_json::from_value::<Config>(json!({
            "databaseUrl": "postgres://plugin@postgres/plugin", "authorizationOrigin": "https://authorization:8443/",
            "workloadIdentity": "fp.workload.abc", "services": services,
        }));
        assert!(read(json!({"origin": "https://gateway:8445"})).is_ok());
        for services in [json!({}), json!({"origin": 1}), json!({"origin": "https://gateway:8445", "extra": "x"}), json!("https://gateway:8445")] {
            assert!(read(services.clone()).is_err(), "{services}");
        }
        // Without the entry it is valid too, and no other member is.
        let mut plain = json!({"databaseUrl": "postgres://plugin@postgres/plugin",
            "authorizationOrigin": "https://authorization:8443/", "workloadIdentity": "fp.workload.abc"});
        assert!(serde_json::from_value::<Config>(plain.clone()).is_ok());
        plain["extra"] = json!("x");
        assert!(serde_json::from_value::<Config>(plain).is_err());
    }

    #[test]
    fn config_accepts_the_audit_writer_of_the_service_and_nothing_else() {
        let read = |added: Value| {
            let mut value = json!({"databaseUrl": "postgres://plugin@postgres/plugin",
                "authorizationOrigin": "https://authorization:8443/", "workloadIdentity": "fp.workload.abc"});
            value.as_object_mut().unwrap().extend(added.as_object().unwrap().clone());
            serde_json::from_value::<Config>(value)
        };
        let audit = json!({"origin": "https://audit:8443", "issuer": "fp.workload.abc", "key": "key"});
        assert!(read(json!({})).is_ok());
        assert_eq!(read(json!({"organization": "org-a", "audit": audit})).unwrap().audit.key, "key");
        for wrong in [json!({"extra": "x"}), json!({"organization": 1}), json!({"organization": null}), json!({"audit": null}),
            json!({"audit": true}), json!({"audit": {"key": "key"}}),
            json!({"audit": {"origin": "https://audit:8443", "issuer": "fp.workload.abc", "key": 1}}),
            json!({"audit": {"origin": "https://audit:8443", "issuer": "fp.workload.abc", "key": "key", "extra": "x"}})] {
            assert!(read(wrong.clone()).is_err(), "{wrong}");
        }
    }
}
