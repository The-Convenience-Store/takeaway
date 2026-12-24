//! Outbound meeting webhooks: endpoints live in the library's `webhook_endpoints` table and each delivery
//! carries an HMAC-SHA256 signature of `{x-takeaway-timestamp}.{body}`, so a captured delivery
//! can't be replayed under a new timestamp.

use std::{
    sync::{Arc, OnceLock},
    time::Duration,
};

use desktop_runtime::{Result, RuntimeHandle, SessionId};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use takeaway_http::TAKEAWAY_USER_AGENT;
use tokio::sync::Semaphore;
use zeroize::Zeroizing;

use super::failure;
use crate::product::secure_store::SecureStore;

const EVENT_MEETING_COMPLETED: &str = "meeting.completed";
const EVENT_NOTE_ENHANCED: &str = "note.enhanced";
const EVENT_TEST: &str = "webhook.test";
const KNOWN_EVENTS: &[&str] = &[EVENT_MEETING_COMPLETED, EVENT_NOTE_ENHANCED];
const MAX_ENDPOINTS: usize = 64;
const MAX_STATUS_LEN: usize = 200;

/// The meeting moments that fire webhooks.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    NoteEnhanced,
    MeetingCompleted,
}
const RETRY_DELAYS_SECS: &[u64] = &[0, 5, 30];
/// The row's `secret` column once the secret lives in the secure store; the column can't be empty.
const SECRET_IN_STORE: &str = "secure-store";

/// Holds each endpoint's signing secret under `webhook:<id>`. Until it is set, secrets stay in
/// the library row.
static SECRETS: OnceLock<Arc<dyn SecureStore>> = OnceLock::new();

pub fn use_secure_store(store: Arc<dyn SecureStore>) {
    let _ = SECRETS.set(store);
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebhookInfo {
    pub id: String,
    pub url: String,
    pub events: Vec<String>,
    pub active: bool,
    pub last_delivery_at: Option<String>,
    pub last_delivery_status: String,
}

impl From<takeaway_db_app::WebhookEndpointRow> for WebhookInfo {
    fn from(row: takeaway_db_app::WebhookEndpointRow) -> Self {
        Self {
            id: row.id,
            url: row.url,
            events: serde_json::from_str(&row.events_json).unwrap_or_default(),
            active: row.active,
            last_delivery_at: row.last_delivery_at,
            last_delivery_status: row.last_delivery_status,
        }
    }
}

/// A new endpoint with its signing secret, which is only shown once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreatedWebhook {
    pub info: WebhookInfo,
    pub secret: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebhookDelivery {
    pub delivered: bool,
    pub status: String,
}

pub async fn list(pool: &SqlitePool) -> Result<Vec<WebhookInfo>> {
    Ok(takeaway_db_app::list_webhook_endpoints(pool)
        .await
        .map_err(failure)?
        .into_iter()
        .map(WebhookInfo::from)
        .collect())
}

pub async fn create(pool: &SqlitePool, url: &str, events: &[String]) -> Result<CreatedWebhook> {
    static CREATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = CREATE.lock().await;
    let url = url.trim();
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err(failure("url must start with http:// or https://"));
    }
    if let Some(unknown) = events
        .iter()
        .find(|event| !KNOWN_EVENTS.contains(&event.as_str()))
    {
        return Err(failure(format!(
            "unknown event '{unknown}'; known events: {}",
            KNOWN_EVENTS.join(", ")
        )));
    }
    if takeaway_db_app::list_webhook_endpoints(pool)
        .await
        .map_err(failure)?
        .len()
        >= MAX_ENDPOINTS
    {
        return Err(failure(format!(
            "at most {MAX_ENDPOINTS} webhook endpoints can be configured"
        )));
    }
    let secret = takeaway_db_app::generate_webhook_secret();
    let id = uuid::Uuid::new_v4().to_string();
    let stored = match SECRETS.get() {
        Some(store) => {
            store
                .write(secret_key(&id), Zeroizing::new(secret.clone()))
                .await?;
            SECRET_IN_STORE
        }
        None => secret.as_str(),
    };
    let row = match takeaway_db_app::insert_webhook_endpoint(
        pool,
        &id,
        url,
        stored,
        &serde_json::to_string(events).map_err(failure)?,
    )
    .await
    {
        Ok(row) => row,
        Err(error) => {
            if let Some(store) = SECRETS.get() {
                let _ = store.remove(secret_key(&id)).await;
            }
            return Err(failure(error));
        }
    };
    Ok(CreatedWebhook {
        info: row.into(),
        secret,
    })
}

pub async fn delete(pool: &SqlitePool, id: &str) -> Result<()> {
    takeaway_db_app::delete_webhook_endpoint(pool, id)
        .await
        .map_err(failure)?;
    if let Some(store) = SECRETS.get()
        && let Err(error) = store.remove(secret_key(id)).await
    {
        tracing::warn!(%error, "could not remove the webhook's signing secret");
    }
    Ok(())
}

pub async fn set_active(pool: &SqlitePool, id: &str, active: bool) -> Result<WebhookInfo> {
    takeaway_db_app::set_webhook_endpoint_active(pool, id, active)
        .await
        .map_err(failure)?
        .map(WebhookInfo::from)
        .ok_or_else(|| failure(format!("webhook '{id}' not found")))
}

pub async fn test(pool: &SqlitePool, id: &str) -> Result<WebhookDelivery> {
    let endpoint = takeaway_db_app::get_webhook_endpoint(pool, id)
        .await
        .map_err(failure)?
        .ok_or_else(|| failure(format!("webhook '{id}' not found")))?;
    let secret = signing_secret(pool, &endpoint).await?;
    let _permit = deliveries().acquire().await.map_err(failure)?;
    let body = envelope(
        EVENT_TEST,
        serde_json::json!({ "message": "This is a test delivery from Takeaway." }),
    );
    let delivery = deliver(&endpoint.url, &secret, EVENT_TEST, &body, &delivery_id()).await;
    record(pool, &endpoint.id, &delivery.status).await;
    Ok(delivery)
}

/// Fans the trigger's event out to every active subscribed endpoint in the background,
/// retrying failures after 5 and 30 seconds.
pub fn dispatch(runtime: &RuntimeHandle, trigger: Trigger, session: SessionId) {
    let event = match trigger {
        Trigger::MeetingCompleted => EVENT_MEETING_COMPLETED,
        Trigger::NoteEnhanced => EVENT_NOTE_ENHANCED,
    };
    let reply = runtime.service(move |services| async move {
        let pool = services.db.pool().clone();
        let endpoints = takeaway_db_app::list_active_webhook_endpoints(&pool)
            .await
            .map_err(failure)?
            .into_iter()
            .filter(|endpoint| subscribes(endpoint, event))
            .take(MAX_ENDPOINTS)
            .collect::<Vec<_>>();
        if endpoints.is_empty() {
            return Ok(());
        }
        let Some(body) = payload(&pool, event, session.0.as_ref()).await? else {
            return Ok(());
        };
        let body: Arc<str> = body.into();
        for endpoint in endpoints {
            let (pool, body) = (pool.clone(), body.clone());
            tokio::spawn(async move {
                let secret = match signing_secret(&pool, &endpoint).await {
                    Ok(secret) => secret,
                    Err(error) => {
                        record(&pool, &endpoint.id, &format!("error: {error}")).await;
                        return;
                    }
                };
                let Ok(_permit) = deliveries().acquire().await else {
                    return;
                };
                let id = delivery_id();
                let mut delivery = WebhookDelivery {
                    delivered: false,
                    status: "not attempted".into(),
                };
                for delay in RETRY_DELAYS_SECS {
                    tokio::time::sleep(Duration::from_secs(*delay)).await;
                    delivery = deliver(&endpoint.url, &secret, event, &body, &id).await;
                    if delivery.delivered {
                        break;
                    }
                }
                if !delivery.delivered {
                    tracing::warn!(status = %delivery.status, "webhook delivery failed");
                }
                record(&pool, &endpoint.id, &delivery.status).await;
            });
        }
        Ok(())
    });
    if let Err(error) = reply {
        tracing::warn!(%error, "webhook dispatch was not admitted");
    }
}

/// The event body, or `None` for a locked note: its content never leaves the Mac.
async fn payload(pool: &SqlitePool, event: &str, session: &str) -> Result<Option<String>> {
    match takeaway_agent_access::readable(pool, session, "[]").await {
        Err(takeaway_agent_access::Error::NotFound(_)) => return Ok(None),
        result => result.map_err(failure)?,
    }
    // Sent when recovery clears the marker, so it never carries part of a transcript.
    let marker = format!("capture_lifecycle_pending:{session}");
    if event == EVENT_MEETING_COMPLETED
        && sqlx::query("SELECT 1 FROM app_settings WHERE id = ?")
            .bind(marker)
            .fetch_optional(pool)
            .await
            .map_err(failure)?
            .is_some()
    {
        return Ok(None);
    }
    let export = takeaway_agent_access::get_meeting_export(pool, session.to_owned())
        .await
        .map_err(failure)?;
    let transcript = export
        .transcripts
        .iter()
        .map(|transcript| transcript.text.trim())
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    Ok(Some(envelope(
        event,
        serde_json::json!({ "meeting": export.meeting, "transcript_text": transcript }),
    )))
}

fn deliveries() -> &'static Semaphore {
    static SLOTS: Semaphore = Semaphore::const_new(4);
    &SLOTS
}

fn subscribes(endpoint: &takeaway_db_app::WebhookEndpointRow, event: &str) -> bool {
    let events: Vec<String> = serde_json::from_str(&endpoint.events_json).unwrap_or_default();
    events.is_empty() || events.iter().any(|subscribed| subscribed == event)
}

fn secret_key(id: &str) -> String {
    format!("webhook:{id}")
}

/// The endpoint's signing secret, moving one still in the library row into the secure store.
async fn signing_secret(
    pool: &SqlitePool,
    endpoint: &takeaway_db_app::WebhookEndpointRow,
) -> Result<Zeroizing<String>> {
    let Some(store) = SECRETS.get() else {
        return Ok(Zeroizing::new(endpoint.secret.clone()));
    };
    if endpoint.secret != SECRET_IN_STORE {
        store
            .write(
                secret_key(&endpoint.id),
                Zeroizing::new(endpoint.secret.clone()),
            )
            .await?;
        sqlx::query("UPDATE webhook_endpoints SET secret = ? WHERE id = ?")
            .bind(SECRET_IN_STORE)
            .bind(&endpoint.id)
            .execute(pool)
            .await
            .map_err(failure)?;
        return Ok(Zeroizing::new(endpoint.secret.clone()));
    }
    store.read(secret_key(&endpoint.id)).await?.ok_or_else(|| {
        failure("the signing secret is missing; delete this webhook and add it again")
    })
}

fn delivery_id() -> String {
    format!("dlv_{}", uuid::Uuid::new_v4().simple())
}

fn envelope(event: &str, data: serde_json::Value) -> String {
    serde_json::json!({
        "id": format!("evt_{}", uuid::Uuid::new_v4().simple()),
        "event": event,
        "created_at": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "data": data,
    })
    .to_string()
}

async fn deliver(
    url: &str,
    secret: &str,
    event: &str,
    body: &str,
    delivery_id: &str,
) -> WebhookDelivery {
    let client = match reqwest::Client::builder()
        .user_agent(TAKEAWAY_USER_AGENT)
        .timeout(Duration::from_secs(10))
        // A redirect would resend the signed body wherever it points; it counts as a failure.
        .redirect(reqwest::redirect::Policy::none())
        .build()
    {
        Ok(client) => client,
        Err(error) => {
            return WebhookDelivery {
                delivered: false,
                status: format!("error: {}", error.without_url()),
            };
        }
    };
    let timestamp = chrono::Utc::now().timestamp().to_string();
    let signed = format!("{timestamp}.{body}");
    let response = client
        .post(url)
        .header("content-type", "application/json")
        .header("x-takeaway-event", event)
        .header("x-takeaway-delivery", delivery_id)
        .header("x-takeaway-timestamp", &timestamp)
        .header(
            "x-takeaway-signature",
            format!("sha256={}", signature(secret, signed.as_bytes())),
        )
        .body(body.to_owned())
        .send()
        .await;
    let (delivered, status) = match response {
        Ok(response) => (
            response.status().is_success(),
            response.status().to_string(),
        ),
        // The URL often carries the receiver's secret, and this status reaches the log.
        Err(error) => (false, format!("error: {}", error.without_url())),
    };
    WebhookDelivery {
        delivered,
        status: status.chars().take(MAX_STATUS_LEN).collect(),
    }
}

async fn record(pool: &SqlitePool, id: &str, status: &str) {
    if let Err(error) = takeaway_db_app::record_webhook_delivery(pool, id, status).await {
        tracing::warn!(%error, "could not record the webhook delivery");
    }
}

/// HMAC-SHA256 (RFC 2104) as lowercase hex.
fn signature(secret: &str, body: &[u8]) -> String {
    const BLOCK: usize = 64;
    let mut key = [0u8; BLOCK];
    if secret.len() > BLOCK {
        key[..32].copy_from_slice(&Sha256::digest(secret.as_bytes()));
    } else {
        key[..secret.len()].copy_from_slice(secret.as_bytes());
    }
    let pad = |byte: u8| key.map(|k| k ^ byte);
    let inner = Sha256::new()
        .chain_update(pad(0x36))
        .chain_update(body)
        .finalize();
    Sha256::new()
        .chain_update(pad(0x5c))
        .chain_update(inner)
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, sync::Mutex};

    use futures::future::BoxFuture;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{header, header_exists, method, path},
    };

    use super::*;

    #[derive(Default)]
    struct MemoryStore(Mutex<BTreeMap<String, String>>);

    impl SecureStore for MemoryStore {
        fn read(&self, key: String) -> BoxFuture<'static, Result<Option<Zeroizing<String>>>> {
            let value = self
                .0
                .lock()
                .unwrap()
                .get(&key)
                .cloned()
                .map(Zeroizing::new);
            Box::pin(async move { Ok(value) })
        }
        fn write(&self, key: String, value: Zeroizing<String>) -> BoxFuture<'static, Result<()>> {
            self.0.lock().unwrap().insert(key, value.to_string());
            Box::pin(async { Ok(()) })
        }
        fn remove(&self, key: String) -> BoxFuture<'static, Result<()>> {
            self.0.lock().unwrap().remove(&key);
            Box::pin(async { Ok(()) })
        }
    }

    /// Keeps tests off the real keychain.
    fn secrets() -> &'static Arc<dyn SecureStore> {
        SECRETS.get_or_init(|| Arc::new(MemoryStore::default()))
    }

    async fn stored(key: String) -> Option<String> {
        secrets()
            .read(key)
            .await
            .unwrap()
            .map(|value| value.to_string())
    }

    async fn with_library<T: Send + 'static>(
        work: impl FnOnce(SqlitePool) -> BoxFuture<'static, Result<T>> + Send + 'static,
    ) -> T {
        secrets();
        let directory = tempfile::tempdir().unwrap();
        let (runtime, ready) = RuntimeHandle::start(desktop_runtime::Profile {
            database: directory.path().join("webhooks.sqlite"),
        })
        .unwrap();
        ready.receive().await.unwrap();
        let result = runtime
            .service(move |services| work(services.db.pool().clone()))
            .unwrap()
            .receive()
            .await
            .unwrap();
        runtime.shutdown().await.unwrap();
        result
    }

    #[tokio::test]
    async fn a_meeting_whose_transcript_is_still_coming_is_not_sent_yet() {
        let waiting = with_library(|pool| {
            Box::pin(async move {
                for sql in [
                    "INSERT INTO sessions (id, title) VALUES ('open', 'Planning')",
                    "INSERT INTO app_settings (id, value_json) VALUES ('capture_lifecycle_pending:open', '{}')",
                ] {
                    sqlx::query(sql).execute(&pool).await.unwrap();
                }
                payload(&pool, EVENT_MEETING_COMPLETED, "open").await
            })
        })
        .await;
        assert_eq!(waiting, None);
    }

    #[tokio::test]
    async fn a_locked_note_is_never_sent() {
        let (locked, open) = with_library(|pool| {
            Box::pin(async move {
                sqlx::query(
                    "INSERT INTO sessions (id, title, locked) VALUES ('locked', 'Private', 1), ('open', 'Planning', 0)",
                )
                .execute(&pool)
                .await
                .unwrap();
                Ok((
                    payload(&pool, EVENT_MEETING_COMPLETED, "locked").await?,
                    payload(&pool, EVENT_MEETING_COMPLETED, "open").await?,
                ))
            })
        })
        .await;
        assert_eq!(locked, None);
        assert!(open.unwrap().contains("Planning"));
    }

    #[tokio::test]
    async fn a_failed_delivery_does_not_record_the_url() {
        let delivery = deliver(
            "http://127.0.0.1:9/services/T000/B000/secret-path",
            "whsec_test",
            EVENT_TEST,
            "{}",
            "dlv_test",
        )
        .await;
        assert!(!delivery.delivered);
        assert!(
            !delivery.status.contains("secret-path"),
            "{}",
            delivery.status
        );
    }

    #[test]
    fn signatures_verify_at_receivers() {
        // Reference vector, precomputed with Python's hmac module.
        assert_eq!(
            signature("whsec_test", b"{\"a\":1}"),
            "51426af50a41dd7ff2cd3f116594734766d4018d15d6fb07169aee5d2959adf5" // gitleaks:allow
        );
    }

    #[tokio::test]
    async fn test_delivery_signs_the_timestamp_and_body_and_is_recorded() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(header("x-takeaway-event", EVENT_TEST))
            .and(header_exists("x-takeaway-signature"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        let url = server.uri();
        let (listed, secret) = with_library(move |pool| {
            Box::pin(async move {
                assert!(create(&pool, "ftp://example.com", &[]).await.is_err());
                let created = create(&pool, &url, &[]).await?;
                assert!(created.secret.starts_with("whsec_"));
                let row = takeaway_db_app::get_webhook_endpoint(&pool, &created.info.id)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    row.secret, SECRET_IN_STORE,
                    "the secret is not in the library"
                );
                let delivery = test(&pool, &created.info.id).await?;
                assert!(delivery.delivered, "{}", delivery.status);
                set_active(&pool, &created.info.id, false).await?;
                Ok((list(&pool).await?, created.secret))
            })
        })
        .await;
        assert_eq!(listed.len(), 1);
        assert!(!listed[0].active);
        assert!(listed[0].last_delivery_at.is_some());
        assert_eq!(listed[0].last_delivery_status, "204 No Content");

        let request = &server.received_requests().await.unwrap()[0];
        let timestamp = request.headers["x-takeaway-timestamp"].to_str().unwrap();
        let mut signed = format!("{timestamp}.").into_bytes();
        signed.extend_from_slice(&request.body);
        assert_eq!(
            request.headers["x-takeaway-signature"].to_str().unwrap(),
            format!("sha256={}", signature(&secret, &signed))
        );
    }

    #[tokio::test]
    async fn a_redirect_is_a_failed_delivery_and_is_not_followed() {
        let server = MockServer::start().await;
        Mock::given(path("/hook"))
            .respond_with(
                ResponseTemplate::new(307)
                    .insert_header("location", format!("{}/elsewhere", server.uri())),
            )
            .mount(&server)
            .await;
        Mock::given(path("/elsewhere"))
            .respond_with(ResponseTemplate::new(204))
            .expect(0)
            .mount(&server)
            .await;
        let delivery = deliver(
            &format!("{}/hook", server.uri()),
            "whsec_test",
            EVENT_TEST,
            "{}",
            "dlv_1",
        )
        .await;
        assert!(!delivery.delivered);
        assert_eq!(delivery.status, "307 Temporary Redirect");
    }

    #[tokio::test]
    async fn a_secret_left_in_the_library_moves_to_the_secure_store_and_leaves_with_the_endpoint() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;
        let url = server.uri();
        let (column, delivered) = with_library(move |pool| {
            Box::pin(async move {
                takeaway_db_app::insert_webhook_endpoint(
                    &pool,
                    "hook-old",
                    &url,
                    "whsec_old",
                    "[]",
                )
                .await
                .map_err(failure)?;
                let delivered = test(&pool, "hook-old").await?.delivered;
                let column = takeaway_db_app::get_webhook_endpoint(&pool, "hook-old")
                    .await
                    .map_err(failure)?
                    .unwrap()
                    .secret;
                Ok((column, delivered))
            })
        })
        .await;
        assert!(delivered);
        assert_eq!(column, SECRET_IN_STORE);
        assert_eq!(
            stored(secret_key("hook-old")).await.as_deref(),
            Some("whsec_old")
        );
        let request = &server.received_requests().await.unwrap()[0];
        let timestamp = request.headers["x-takeaway-timestamp"].to_str().unwrap();
        let mut signed = format!("{timestamp}.").into_bytes();
        signed.extend_from_slice(&request.body);
        assert_eq!(
            request.headers["x-takeaway-signature"].to_str().unwrap(),
            format!("sha256={}", signature("whsec_old", &signed))
        );

        with_library(|pool| {
            Box::pin(async move {
                takeaway_db_app::insert_webhook_endpoint(
                    &pool,
                    "hook-gone",
                    "https://example.com",
                    SECRET_IN_STORE,
                    "[]",
                )
                .await
                .map_err(failure)?;
                secrets()
                    .write(secret_key("hook-gone"), Zeroizing::new("whsec_gone".into()))
                    .await?;
                delete(&pool, "hook-gone").await
            })
        })
        .await;
        assert_eq!(stored(secret_key("hook-gone")).await, None);
    }
}
