use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Instant, SystemTime};

use takeaway_audio::AudioProvider;
use takeaway_transcript::IdentityAssignment;

use crate::ListenerRuntime;

pub const SESSION_SUPERVISOR_PREFIX: &str = "session_supervisor_";

pub fn session_span(session_id: &str) -> tracing::Span {
    tracing::info_span!("session", takeaway.session.id = %session_id)
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SessionParams {
    pub session_id: String,
    #[serde(default)]
    pub retain_audio: Option<bool>,
    pub languages: Vec<takeaway_language::Language>,
    pub onboarding: bool,
    pub model: String,
    pub base_url: String,
    pub api_key: String,
    pub keywords: Vec<String>,
    #[serde(default)]
    pub mic_device: Option<String>,
    #[serde(default)]
    pub participant_human_ids: Vec<String>,
    #[serde(default)]
    pub self_human_id: Option<String>,
    /// Persisted speaker identities of the transcript being captured, so the
    /// live segments name speakers the same way the settled render does.
    #[serde(default)]
    pub speaker_assignments: Vec<IdentityAssignment>,
    /// The capture start time the lifecycle marker records, in Unix milliseconds. The recorder
    /// stamps recovery chunks with this exact value so recovery can match a chunk to its attempt
    /// even when the wall clock moves between attempts. `None` falls back to the recorder's own
    /// clock sample for callers that do not set it.
    #[serde(default)]
    pub capture_started_at_ms: Option<u64>,
    /// Keep any existing playback archive even when this attempt uses `retain_audio == Some(false)`:
    /// the recorder writes only recovery chunks for the new attempt and suppresses both the
    /// session-wide `.delete-audio-on-stop` marker and stop-time archive unlink.
    #[serde(default)]
    pub preserve_existing_archive: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SessionConfigUpdate {
    pub session_id: String,
    pub languages: Vec<takeaway_language::Language>,
    #[serde(default)]
    pub participant_human_ids: Vec<String>,
    #[serde(default)]
    pub self_human_id: Option<String>,
    #[serde(default)]
    pub speaker_assignments: Vec<IdentityAssignment>,
}

#[derive(Clone)]
pub struct SessionContext {
    pub runtime: Arc<dyn ListenerRuntime>,
    pub audio: Arc<dyn AudioProvider>,
    pub capture_id: Option<String>,
    pub params: SessionParams,
    pub app_dir: PathBuf,
    pub started_at_instant: Instant,
    pub started_at_system: SystemTime,
}

pub fn session_supervisor_name(session_id: &str) -> String {
    format!("{}{}", SESSION_SUPERVISOR_PREFIX, session_id)
}
