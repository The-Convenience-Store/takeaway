use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

use desktop_runtime::{Result, RuntimeHandle, ServiceError, SessionId};
use futures::future::BoxFuture;
use serde_json::{Value, json};
use takeaway_listener_core::actors::SessionParams;
use takeaway_listener2_core::{BatchParams, BatchProvider};

use super::{
    capture::{CaptureConfig, StartResolver},
    model::{Retention, failure},
    recovery::RecoveryResolver,
};
use crate::product::settings;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProviderKind {
    Stt,
    Llm,
}

impl ProviderKind {
    pub fn key(self) -> &'static str {
        match self {
            Self::Stt => "stt",
            Self::Llm => "llm",
        }
    }

    /// The allowance the hosted provider of this kind draws on.
    pub fn allowance(self) -> &'static str {
        match self {
            Self::Stt => crate::product::account::TRANSCRIPTION,
            Self::Llm => crate::product::account::LANGUAGE,
        }
    }
}

pub struct CloudAccess {
    pub access_token: String,
    pub user_id: String,
    /// Whether the plan has transcription time left.
    pub speech: bool,
    /// Whether the plan has anything left for summaries and chat.
    pub language: bool,
}

pub struct LocalRequest {
    pub model: String,
    pub file: Option<PathBuf>,
    pub batch: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OnDeviceStatus {
    pub soniqo_available: bool,
    pub apple_speech_available: bool,
    pub installed_stt_models: std::collections::BTreeSet<String>,
    pub apple_foundation_unavailable: Option<String>,
}

pub type OnDeviceResolver = Arc<dyn Fn() -> BoxFuture<'static, OnDeviceStatus> + Send + Sync>;

pub type CloudResolver = Arc<dyn Fn() -> BoxFuture<'static, Result<CloudAccess>> + Send + Sync>;
pub type LocalResolver =
    Arc<dyn Fn(LocalRequest) -> BoxFuture<'static, Result<String>> + Send + Sync>;
pub type SecretResolver =
    Arc<dyn Fn(ProviderKind, String) -> BoxFuture<'static, Result<Option<String>>> + Send + Sync>;
pub type SecretWriter =
    Arc<dyn Fn(ProviderKind, String, String) -> BoxFuture<'static, Result<()>> + Send + Sync>;

#[derive(Clone)]
pub struct ProviderServices {
    pub runtime: RuntimeHandle,
    pub api_url: String,
    pub cloud: CloudResolver,
    pub local: LocalResolver,
    pub on_device: OnDeviceResolver,
    pub secret: SecretResolver,
    pub secret_write: SecretWriter,
}

pub struct Connection {
    pub provider: String,
    pub model: String,
    pub base_url: String,
    pub api_key: String,
    pub self_human_id: Option<String>,
}

pub struct Preferences {
    values: settings::Snapshot,
    providers: BTreeMap<String, Value>,
}

impl Preferences {
    pub fn value(&self, key: &str) -> &Value {
        self.values.get(key).map_or(&Value::Null, |v| &v.value)
    }

    pub fn text(&self, key: &str) -> String {
        self.value(key).as_str().unwrap_or_default().trim().into()
    }

    pub fn strings(&self, key: &str) -> Result<Vec<String>> {
        let value = self.value(key);
        match value {
            Value::String(text) if text.is_empty() => Ok(Vec::new()),
            Value::String(text) => serde_json::from_str(text).map_err(failure),
            Value::Array(_) => serde_json::from_value(value.clone()).map_err(failure),
            _ => Ok(Vec::new()),
        }
    }

    /// The transcription languages: the main language first, then the additional
    /// spoken ones, one per base language; unknown codes are skipped.
    pub fn languages(&self) -> Result<Vec<takeaway_language::Language>> {
        let mut languages: Vec<takeaway_language::Language> = Vec::new();
        for value in [self.text("ai_language")]
            .into_iter()
            .chain(self.strings("spoken_languages")?)
        {
            if let Ok(language) = value.parse::<takeaway_language::Language>()
                && !languages
                    .iter()
                    .any(|seen| seen.iso639() == language.iso639())
            {
                languages.push(language);
            }
        }
        Ok(languages)
    }

    pub(crate) fn provider(&self, kind: ProviderKind, provider: &str) -> &Value {
        self.providers
            .get(&format!("ai_provider:{}:{provider}", kind.key()))
            .unwrap_or(&Value::Null)
    }
}

pub async fn preferences(runtime: &RuntimeHandle) -> Result<Preferences> {
    runtime.submit(|services| async move {
        let rows = services.executor.execute(
            "SELECT id, CASE WHEN length(CAST(value_json AS BLOB)) <= 524288 THEN value_json END AS value_json, length(CAST(value_json AS BLOB)) > 524288 AS oversized, 0 AS source_rank FROM app_settings WHERE id NOT LIKE 'capture_%' AND id NOT LIKE 'gpui_%' AND id NOT LIKE 'session_audio_retention_exempt:%'".into(),
            vec![],
        ).await.map_err(failure)?;
        let values = settings::decode(&rows)?;
        let mut providers = BTreeMap::new();
        for row in &rows {
            let id = row["id"].as_str().unwrap_or_default();
            if row["source_rank"] != 0 || !id.starts_with("ai_provider:") { continue; }
            let value = serde_json::from_str(row["value_json"].as_str().unwrap_or("null")).map_err(failure)?;
            providers.insert(id.into(), value);
        }
        Ok(Preferences { values, providers })
    })?.receive().await
}

impl ProviderServices {
    pub fn ai_services(
        &self,
        capture_active: super::ai::CaptureActivity,
    ) -> Result<super::ai_view::AiViewServices> {
        let approvals = super::tools::Approvals::default();
        Ok(super::ai_view::AiViewServices {
            ai: Arc::new(super::ai::AiServices::new(
                self.runtime.clone(),
                self.ai_resolver(),
                super::tools::executor(self.runtime.clone(), approvals.clone()),
                capture_active,
            )?),
            context: super::context::resolver(self.runtime.clone()),
            approvals,
        })
    }

    pub fn start_resolver(&self) -> StartResolver {
        let services = self.clone();
        Arc::new(move |session| {
            let services = services.clone();
            Box::pin(async move { services.capture(session).await })
        })
    }

    pub fn recovery_resolver(&self) -> RecoveryResolver {
        let services = self.clone();
        Arc::new(move |session, path| {
            let services = services.clone();
            Box::pin(async move { services.batch(session, path).await })
        })
    }

    pub async fn connection(
        &self,
        preferences: &Preferences,
        kind: ProviderKind,
        batch: bool,
    ) -> Result<Connection> {
        let provider = preferences.text(&format!("current_{}_provider", kind.key()));
        let model = preferences.text(&format!("current_{}_model", kind.key()));
        if provider.is_empty() || model.is_empty() {
            return Err(failure("Choose a provider and model in settings."));
        }
        let config = preferences.provider(kind, &provider);
        let mut connection = Connection {
            provider,
            model,
            base_url: String::new(),
            api_key: String::new(),
            self_human_id: None,
        };
        let local = matches!(kind, ProviderKind::Stt)
            && is_local(&connection.provider, &connection.model)
            || matches!(kind, ProviderKind::Llm) && connection.provider == "local";
        if local {
            let file = if connection.provider == "local_file" || connection.model == "local-file" {
                let path = preferences.text("local_stt_model_path");
                if path.is_empty() {
                    return Err(failure("Choose a local transcription model file."));
                }
                Some(PathBuf::from(path))
            } else {
                None
            };
            connection.base_url = (self.local)(LocalRequest {
                model: connection.model.clone(),
                file,
                batch,
            })
            .await?;
            if connection.base_url.is_empty() {
                return Err(failure("The local model did not return a ready endpoint."));
            }
            if matches!(kind, ProviderKind::Llm) {
                connection.provider = "custom".into();
            }
            return Ok(connection);
        }
        if connection.provider == "takeaway" {
            let access = (self.cloud)().await?;
            if access.access_token.is_empty() {
                // No token at all: no session, which is a sign-in.
                return Err(desktop_runtime::ServiceError::SignedOut(
                    "Sign in to use Takeaway AI.".into(),
                ));
            }
            let left = match kind {
                ProviderKind::Stt => access.speech,
                ProviderKind::Llm => access.language,
            };
            if !left {
                return Err(failure(crate::product::account::PLAN_LIMIT));
            }
            // Hosted credentials only travel to the configured first-party API.
            connection.base_url = format!("{}/{}", self.api_url.trim_end_matches('/'), kind.key());
            connection.api_key = access.access_token;
            connection.self_human_id = Some(access.user_id);
            connection.provider = "takeaway".into();
        } else {
            connection.base_url = config["base_url"]
                .as_str()
                .unwrap_or_default()
                .trim()
                .into();
            if connection.base_url.is_empty() {
                connection.base_url = match kind {
                    ProviderKind::Stt => stt_base(&connection.provider),
                    ProviderKind::Llm => super::provider::default_base(&connection.provider),
                }
                .ok_or_else(|| failure("Configure this provider's base URL."))?;
            }
            connection.api_key = (self.secret)(kind, connection.provider.clone())
                .await?
                .unwrap_or_else(|| config["api_key"].as_str().unwrap_or_default().into())
                .trim()
                .into();
            if connection.api_key.trim().is_empty()
                && ((matches!(kind, ProviderKind::Stt)
                    && !matches!(connection.provider.as_str(), "nvidia" | "custom"))
                    || (matches!(kind, ProviderKind::Llm)
                        && !matches!(
                            connection.provider.as_str(),
                            "ollama" | "lmstudio" | "custom" | "apple_foundation"
                        )))
            {
                return Err(failure("Save this provider's API key in secure settings."));
            }
        }
        let url = reqwest::Url::parse(&connection.base_url)
            .map_err(|_| failure("Invalid provider URL."))?;
        let has_api_key = !connection.api_key.trim().is_empty();
        let allow_http = crate::product::providers::is_private_network_url(&url) || !has_api_key;
        if (url.scheme() != "https" && !(allow_http && url.scheme() == "http"))
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err(failure(
                "Provider URL must use HTTPS, or HTTP on a local network, without embedded credentials.",
            ));
        }
        Ok(connection)
    }

    pub async fn capture(&self, session: SessionId) -> Result<CaptureConfig> {
        let preferences = preferences(&self.runtime).await?;
        let provider = preferences.text("current_stt_provider");
        let model = preferences.text("current_stt_model");
        // Recording itself needs no hosted key: batch() checks sign-in and hours for each chunk,
        // so a meeting is still recorded offline or signed out and waits to be transcribed.
        let connection = if hosted_stt(&provider, &model) {
            Connection {
                provider,
                model,
                base_url: String::new(),
                api_key: String::new(),
                self_human_id: None,
            }
        } else {
            self.connection(&preferences, ProviderKind::Stt, false)
                .await?
        };
        let (memo, participants, mut keywords) = self.session_hints(session.clone()).await?;
        let self_human_id = self
            .runtime
            .submit(|services| async move { super::speaker::load_self_identity(&services).await })?
            .receive()
            .await?
            .human_id
            .or(connection.self_human_id);
        // First, so a long invite list cannot push them past the cap.
        keywords.splice(
            0..0,
            preferences.strings("personalization_dictionary_terms")?,
        );
        normalize_keywords(&mut keywords);
        let retention = Retention::from_setting(preferences.value("audio_retention"))?;
        let languages = preferences.languages()?;
        if connection.provider == "nvidia" && languages.len() > 1 {
            return Err(ServiceError::Unsupported(
                "NVIDIA Speech NIM live transcription supports at most one spoken language.".into(),
            ));
        }
        let mut base_url = connection.base_url;
        if connection.provider == "nvidia"
            && let Ok(mut parsed) = reqwest::Url::parse(&base_url)
            && !parsed.query_pairs().any(|(key, _)| key == "provider")
        {
            parsed.query_pairs_mut().append_pair("provider", "nvidia");
            base_url = parsed.into();
        }
        let params = SessionParams {
            session_id: session.0.to_string(),
            retain_audio: Some(retention != Retention::Never),
            languages,
            onboarding: false,
            model: connection.model,
            base_url,
            api_key: connection.api_key,
            keywords,
            mic_device: Some(preferences.text("microphone_device")).filter(|s| !s.is_empty()),
            participant_human_ids: participants,
            self_human_id,
            speaker_assignments: Vec::new(),
            capture_started_at_ms: None,
            preserve_existing_archive: false,
        };
        Ok(CaptureConfig {
            params,
            provider: connection.provider,
            retention,
            memo,
            recovery: Some(self.recovery_resolver()),
        })
    }

    pub async fn batch(&self, session: SessionId, path: PathBuf) -> Result<BatchParams> {
        let preferences = preferences(&self.runtime).await?;
        let connection = self
            .connection(&preferences, ProviderKind::Stt, true)
            .await?;
        // Someone else's audio waits for them: it is neither sent nor billed here.
        if connection.provider == "takeaway"
            && super::recovery::keeps_account_ids(&self.api_url)
            && let Some(owner) =
                super::recovery::recorded_by(&self.runtime, &session, &path).await?
            && owner != (self.cloud)().await?.user_id
        {
            return Err(desktop_runtime::ServiceError::Busy);
        }
        let (_, _, mut keywords) = self.session_hints(session.clone()).await?;
        keywords.splice(
            0..0,
            preferences.strings("personalization_dictionary_terms")?,
        );
        normalize_keywords(&mut keywords);
        let provider = batch_provider(&connection.provider, &connection.model)?;
        let languages = preferences.languages()?;
        if let Some(adapter) = provider.to_adapter_kind()
            && !adapter.is_supported_languages_batch(&languages, Some(&connection.model))
        {
            return Err(failure(
                "Selected batch model does not support the meeting languages.",
            ));
        }
        Ok(BatchParams {
            session_id: session.0.to_string(),
            provider,
            file_path: path
                .to_str()
                .ok_or_else(|| failure("Audio path is not valid UTF-8."))?
                .into(),
            model: Some(connection.model),
            base_url: connection.base_url,
            api_key: connection.api_key,
            languages,
            keywords,
            num_speakers: None,
            min_speakers: None,
            max_speakers: None,
            known_speakers: Vec::new(),
            trim_pauses: self.has_recording_gaps(session).await,
        })
    }

    /// Whether the note recorded a pause or a sleep: only then does a hosted upload look for
    /// silence to leave out.
    pub(crate) async fn has_recording_gaps(&self, session: SessionId) -> bool {
        let Ok(reply) = self.runtime.submit(move |services| async move {
            let rows = services
                .executor
                .execute(
                    "SELECT 1 FROM sessions WHERE id = ? AND deleted_at IS NULL AND json_valid(metadata_json) AND (json_array_length(metadata_json, '$.pause_gaps') > 0 OR json_array_length(metadata_json, '$.sleep_gaps') > 0 OR json_extract(metadata_json, '$.paused_at') IS NOT NULL)".into(),
                    vec![json!(session)],
                )
                .await
                .map_err(failure)?;
            Ok(!rows.is_empty())
        }) else {
            return false;
        };
        reply.receive().await.unwrap_or(false)
    }

    pub(crate) async fn session_hints(
        &self,
        session: SessionId,
    ) -> Result<(String, Vec<String>, Vec<String>)> {
        self.runtime.submit(move |services| async move {
            let rows = services.executor.execute(
                "SELECT s.title, COALESCE(d.body, '') AS memo, COALESCE(d.body_format, 'prosemirror_json') AS body_format FROM sessions s LEFT JOIN session_documents d ON d.session_id = s.id AND d.kind = 'note' AND d.deleted_at IS NULL WHERE s.id = ? AND s.deleted_at IS NULL AND (s.locked = 0 OR s.id IN (SELECT value FROM json_each(?))) LIMIT 1".into(),
                vec![json!(session), super::access::param()],
            ).await.map_err(failure)?;
            let row = rows.first().ok_or_else(|| failure("Meeting is missing or locked."))?;
            // These are hints: a note that can't be converted must not stop a recording. The error
            // can hold the note's words, so it stays out of the log.
            let memo = super::context::markdown(row["memo"].as_str().unwrap_or_default(), row["body_format"].as_str().unwrap_or_default()).unwrap_or_else(|_| {
                tracing::warn!("note text left out of the recording hints");
                String::new()
            });
            let mut keywords = vec![row["title"].as_str().unwrap_or_default().into()];
            let participants = services.executor.execute(
                "SELECT p.human_id, COALESCE(NULLIF(h.name, ''), p.display_name) AS name FROM session_participants p LEFT JOIN humans h ON h.id = p.human_id AND h.deleted_at IS NULL WHERE p.session_id = ? AND p.source <> 'excluded' AND p.deleted_at IS NULL ORDER BY p.id LIMIT 500".into(), vec![json!(session)]
            ).await.map_err(failure)?;
            let mut ids = Vec::new();
            for participant in participants {
                if let Some(id) = participant["human_id"].as_str().filter(|id| !id.is_empty()) { ids.push(id.into()); }
                if let Some(name) = participant["name"].as_str() { keywords.push(name.into()); }
            }
            Ok((memo, ids, keywords))
        })?.receive().await
    }
}

pub(crate) fn normalize_keywords(values: &mut Vec<String>) {
    let mut seen = std::collections::HashSet::new();
    values.retain_mut(|value| {
        *value = value.trim().to_owned();
        !value.is_empty() && value.len() <= 256 && seen.insert(value.to_lowercase())
    });
    values.truncate(50);
}

/// The hosted transcription provider is selected with a hosted model.
pub(crate) fn hosted_stt(provider: &str, model: &str) -> bool {
    provider == "takeaway" && !model.is_empty() && !is_local(provider, model)
}

pub(crate) fn is_local(provider: &str, model: &str) -> bool {
    matches!(
        provider,
        "local_file" | "soniqo" | "apple_speech" | "apple-speech"
    ) || (matches!(provider, "takeaway")
        && (model.starts_with("soniqo-") || model == "apple-speech" || model == "local-file"))
}

pub(crate) fn batch_provider(provider: &str, model: &str) -> Result<BatchProvider> {
    if provider == "local_file" || model == "local-file" {
        return Ok(BatchProvider::WhisperLocal);
    }
    if is_local(provider, model) {
        return Ok(if model.starts_with("soniqo-") {
            BatchProvider::Soniqo
        } else if model == "apple-speech" {
            BatchProvider::AppleSpeech
        } else {
            BatchProvider::Am
        });
    }
    match provider {
        "custom" | "cloudflare_workers_ai" => Ok(BatchProvider::Deepgram),
        "takeaway" => Ok(BatchProvider::Takeaway),
        provider => provider.parse().map_err(failure),
    }
}

fn stt_base(provider: &str) -> Option<String> {
    let base = match provider {
        "assemblyai" => "https://api.assemblyai.com",
        "gladia" => "https://api.gladia.io",
        "openrouter" => "https://openrouter.ai/api/v1",
        "siliconflow" => "https://api.siliconflow.com/v1",
        "zai" => "https://api.z.ai/api/paas/v4",
        "wisprflow" => "https://platform-api.wisprflow.ai",
        "azure_speech" | "aws_transcribe" | "cloudflare_workers_ai" | "custom" => return None,
        value => {
            return value
                .parse::<speech_client::Provider>()
                .ok()
                .map(|p| p.default_api_base().into());
        }
    };
    Some(base.into())
}

/// The `ai-provider-api-keys` scope in the secure store named by `identifier`.
pub const PROVIDER_KEYS: &str = "ai-provider-api-keys";

static KEYCHAIN: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Whether a provider has a saved key, without reading it. `false` when that isn't known.
pub fn key_is_saved(kind: ProviderKind, provider: &str) -> bool {
    KEYCHAIN.get().is_some_and(|identifier| {
        takeaway_desktop_identity::SecureStore::keyring(identifier)
            .holds(PROVIDER_KEYS, &format!("{}:{provider}", kind.key()))
            == Ok(true)
    })
}

/// Provider keys saved for this identifier, chunked when long.
pub fn keyring_secrets(identifier: String) -> SecretResolver {
    // Remembered for `key_is_saved`, which the app's one identifier is enough for.
    let _ = KEYCHAIN.set(identifier.clone());
    store_secrets(takeaway_desktop_identity::SecureStore::keyring(&identifier))
}

pub fn store_secrets<F, S>(store: takeaway_desktop_identity::SecureStore<F>) -> SecretResolver
where
    F: Fn(&str, &str) -> keyring::Result<S> + Send + Sync + 'static,
    S: takeaway_desktop_identity::SecretSlot,
{
    let store = Arc::new(store);
    Arc::new(move |kind, provider| {
        let store = store.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                store
                    .read(PROVIDER_KEYS, &format!("{}:{provider}", kind.key()))
                    .map_err(failure)
            })
            .await
            .map_err(failure)?
        })
    })
}

/// Saves provider keys for this identifier, chunked when long.
/// Passing an empty value removes the entry so disconnecting clears keyring state cleanly.
pub fn keyring_writer(identifier: String) -> SecretWriter {
    store_writer(takeaway_desktop_identity::SecureStore::keyring(&identifier))
}

pub fn store_writer<F, S>(store: takeaway_desktop_identity::SecureStore<F>) -> SecretWriter
where
    F: Fn(&str, &str) -> keyring::Result<S> + Send + Sync + 'static,
    S: takeaway_desktop_identity::SecretSlot,
{
    let store = Arc::new(store);
    Arc::new(move |kind, provider, value| {
        let store = store.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let key = format!("{}:{provider}", kind.key());
                if value.is_empty() {
                    store.delete(PROVIDER_KEYS, &key)
                } else {
                    store.write(PROVIDER_KEYS, &key, &value)
                }
                .map_err(failure)
            })
            .await
            .map_err(failure)?
        })
    })
}
