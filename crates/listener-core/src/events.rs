use takeaway_transcript::{FinalizedWord, PartialWord};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LiveTranscriptDelta {
    pub new_words: Vec<FinalizedWord>,
    pub replaced_ids: Vec<String>,
    pub partials: Vec<PartialWord>,
}

#[derive(serde::Serialize, serde::Deserialize, Clone)]
#[serde(tag = "type")]
pub enum SessionLifecycleEvent {
    #[serde(rename = "inactive")]
    Inactive {
        session_id: String,
        audio_path: Option<String>,
        error: Option<String>,
    },
    #[serde(rename = "active")]
    Active { session_id: String },
    #[serde(rename = "finalizing")]
    Finalizing { session_id: String },
}

#[derive(serde::Serialize, serde::Deserialize, Clone)]
#[serde(tag = "type")]
pub enum SessionProgressEvent {
    #[serde(rename = "audio_initializing")]
    AudioInitializing { session_id: String },
    #[serde(rename = "audio_ready")]
    AudioReady {
        session_id: String,
        device: Option<String>,
    },
}

#[derive(serde::Serialize, serde::Deserialize, Clone)]
#[serde(tag = "type")]
pub enum SessionErrorEvent {
    #[serde(rename = "audio_error")]
    AudioError {
        session_id: String,
        error: String,
        device: Option<String>,
        is_fatal: bool,
    },
}

#[derive(serde::Serialize, serde::Deserialize, Clone)]
#[serde(tag = "type")]
pub enum SessionDataEvent {
    #[serde(rename = "audio_amplitude")]
    AudioAmplitude {
        session_id: String,
        mic: u16,
        speaker: u16,
    },
    /// Whether the microphone can only hear the local user: true when the default output is a
    /// headphone, so no far-end audio reaches the mic. Emitted each time capture (re)starts.
    #[serde(rename = "mic_isolated")]
    MicIsolated { session_id: String, value: bool },
    /// The mic delivered exact digital silence for `ratio` of the last few seconds. Bluetooth
    /// headsets in call mode gate their mic between words, and those words never reach the
    /// transcript. Emitted at most once per capture stream.
    #[serde(rename = "mic_dropouts")]
    MicDropouts { session_id: String, ratio: f32 },
}
