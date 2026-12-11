use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Instant, SystemTime};

use takeaway_audio::AudioProvider;
use takeaway_transcript::IdentityAssignment;

use crate::{ListenerRuntime, TranscriptionMode};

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
    #[serde(default)]
    pub transcription_mode: TranscriptionMode,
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

// The single transcription mode policy: every capture path (app capture, listener root,
// direct listener users) resolves through this function. Takeaway records during the meeting
// and transcribes the recording when it ends, with every provider and on every plan.
pub fn resolve_transcription_mode(
    _requested: TranscriptionMode,
    _base_url: &str,
    _model: &str,
    _languages: &[takeaway_language::Language],
) -> TranscriptionMode {
    TranscriptionMode::Batch
}

impl SessionParams {
    pub fn effective_transcription_mode(&self) -> TranscriptionMode {
        resolve_transcription_mode(
            self.transcription_mode,
            &self.base_url,
            &self.model,
            &self.languages,
        )
    }
}

#[derive(Clone)]
pub struct SessionContext {
    pub runtime: Arc<dyn ListenerRuntime>,
    pub audio: Arc<dyn AudioProvider>,
    pub capture_id: Option<String>,
    pub requested_transcription_mode: TranscriptionMode,
    pub params: SessionParams,
    pub app_dir: PathBuf,
    pub started_at_instant: Instant,
    pub started_at_system: SystemTime,
}

pub fn session_supervisor_name(session_id: &str) -> String {
    format!("{}{}", SESSION_SUPERVISOR_PREFIX, session_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deserializes_missing_transcription_mode_as_batch() {
        let value = serde_json::json!({
            "session_id": "session",
            "languages": [],
            "onboarding": false,
            "model": "nova-3-general",
            "base_url": "https://api.deepgram.com/v1",
            "api_key": "test-key",
            "keywords": [],
        });

        let params: SessionParams = serde_json::from_value(value).unwrap();

        assert_eq!(params.transcription_mode, TranscriptionMode::Batch);
    }
}
