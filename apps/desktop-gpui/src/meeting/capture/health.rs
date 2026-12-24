//! What the listener's signals say about the capture's health.

use std::time::{Duration, Instant};

use super::Health;

/// Sound has to keep coming in this long before the warning is taken down.
pub(super) const SOUND_BACK: Duration = Duration::from_secs(3);

/// Whether the bar still warns that audio was interrupted. The note keeps the incident either way.
#[derive(Default)]
pub(super) struct Interruption {
    pub(super) warn: bool,
    pub(super) sound_since: Option<Instant>,
}

impl Interruption {
    pub(super) fn lost(&mut self, error: &str) {
        self.warn |= !error.starts_with("audio_storage_");
        self.sound_since = None;
    }

    /// True when this level is the one that takes the warning down.
    pub(super) fn heard(&mut self, mic: u16, speaker: u16) -> bool {
        if !self.warn || (mic == 0 && speaker == 0) {
            return false;
        }
        let back = self.sound_since.get_or_insert_with(Instant::now).elapsed() >= SOUND_BACK;
        self.warn = !back;
        back
    }
}

/// The listener reports channel health on the audio error channel; these update the capture health
/// instead of being treated as errors. Returns whether
/// the signal reports a lost channel, or `None` for anything else.
pub(super) fn update_health(health: &mut Health, error: &str) -> Option<bool> {
    match error {
        "audio_capture_ready" => health.unavailable = false,
        "audio_capture_unavailable" => {
            health.unavailable = true;
            return Some(true);
        }
        "audio_mic_ready" => health.mic = Some(true),
        "audio_speaker_ready" => health.speaker = Some(true),
        "audio_disk_low" => health.disk_low = true,
        "audio_disk_ok" => health.disk_low = false,
        _ if error.contains("Disk is full") => {
            health.disk_full = true;
            return Some(true);
        }
        _ if error.starts_with("audio_mic_unavailable:") => {
            health.mic = Some(false);
            return Some(true);
        }
        _ if error.starts_with("audio_speaker_unavailable:") => {
            health.speaker = Some(false);
            return Some(true);
        }
        _ => return None,
    }
    Some(false)
}
