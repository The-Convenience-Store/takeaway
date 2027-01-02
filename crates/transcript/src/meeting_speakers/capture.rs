//! Recording the evidence while a call is captured on the Mac.

use takeaway_audio::meeting::{
    CallPlatform, CaptureInstant, MeetingCaptureEvent, ObservationSource, SpeakerObservation,
};

use super::*;

/// A reader silent this long was lost; it reports at least every 5 s (Meet) or 1 s (helper).
const READER_LEASE_MS: i64 = 12_000;
const MAX_TRACK_EVENTS: usize = 10_000;
const MAX_ROSTER_ROWS: usize = 500;
const MAX_PARTICIPANTS: usize = 2_000;
const MAX_TEXT_CHARS: usize = 200;

impl From<CallPlatform> for MeetingEvidencePlatform {
    fn from(platform: CallPlatform) -> Self {
        match platform {
            CallPlatform::GoogleMeet => Self::GoogleMeet,
            CallPlatform::Zoom => Self::Zoom,
            CallPlatform::MicrosoftTeams => Self::MicrosoftTeams,
            CallPlatform::Webex => Self::Webex,
        }
    }
}

fn millis(at: CaptureInstant) -> i64 {
    at.as_millis().round() as i64
}

fn clean(text: &str) -> Option<String> {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (!text.is_empty()).then(|| text.chars().take(MAX_TEXT_CHARS).collect())
}

fn open_gap_at(gaps: &[MeetingEvidenceGap]) -> bool {
    gaps.last().is_some_and(|gap| gap.end_ms.is_none())
}

impl MeetingSpeakerEvidence {
    /// Every helper event of this capture.
    pub fn apply(&mut self, event: &MeetingCaptureEvent) {
        match event {
            MeetingCaptureEvent::Observation(observation) => self.observe(observation),
            MeetingCaptureEvent::ObservationUnavailable { at, .. } => {
                if let Some(track) = self.native.as_mut() {
                    track.lose(millis(*at));
                }
            }
            MeetingCaptureEvent::Paused { at } => self.pause(millis(*at)),
            MeetingCaptureEvent::Resumed { at } => {
                if let Some(pause) = self.pauses.last_mut()
                    && pause.end_ms.is_none()
                {
                    pause.end_ms = Some(millis(*at).max(pause.start_ms));
                }
            }
            MeetingCaptureEvent::Ended { at, .. } => self.close(*at),
            MeetingCaptureEvent::TrackStatus { .. }
            | MeetingCaptureEvent::MicProcessingChanged { .. } => {}
        }
    }

    /// A reader's report for this capture. Reports for another capture, after the end, or inside
    /// a pause are dropped: nothing is carried across a pause or into another recording.
    pub fn observe(&mut self, observation: &SpeakerObservation) {
        if observation.capture.capture_id != self.capture_id || self.ended_at_ms.is_some() {
            return;
        }
        let at = millis(observation.at);
        if self.paused_at(at) {
            return;
        }
        let browser = observation.source == ObservationSource::BrowserExtension;
        let platform = MeetingEvidencePlatform::from(observation.platform);
        let slot = if browser {
            &mut self.browser
        } else {
            &mut self.native
        };
        let track = slot.get_or_insert_with(|| MeetingEvidenceTrack {
            platform,
            participants: Vec::new(),
            rosters: Vec::new(),
            cues: Vec::new(),
            gaps: Vec::new(),
            last_heard_ms: at,
        });
        track.record(observation, at, platform, browser, &self.pauses);
    }

    /// The live transcription stream reconnected: its voice indices start over.
    pub fn provider_restarted(&mut self, at: CaptureInstant) {
        let at = millis(at);
        if self.ended_at_ms.is_none()
            && self
                .provider_restarts_ms
                .last()
                .is_none_or(|&last| at > last)
        {
            self.provider_restarts_ms.push(at);
        }
    }

    /// The capture ended, for any reason and whether or not live transcription ran.
    pub fn close(&mut self, at: CaptureInstant) {
        self.ended_at_ms.get_or_insert(millis(at));
    }

    fn pause(&mut self, at: i64) {
        if self.ended_at_ms.is_none() && !open_gap_at(&self.pauses) {
            self.pauses.push(MeetingEvidenceGap {
                start_ms: at,
                end_ms: None,
            });
        }
    }

    fn paused_at(&self, at: i64) -> bool {
        self.pauses
            .iter()
            .any(|pause| pause.start_ms <= at && pause.end_ms.is_none_or(|end| at < end))
    }
}

impl MeetingEvidenceTrack {
    fn lose(&mut self, at: i64) {
        if !open_gap_at(&self.gaps) {
            self.gaps.push(MeetingEvidenceGap {
                start_ms: at.max(self.last_heard_ms),
                end_ms: None,
            });
        }
    }

    fn interrupted(&self, pauses: &[MeetingEvidenceGap], from: i64, to: i64) -> bool {
        self.gaps
            .iter()
            .chain(pauses)
            .any(|gap| gap.start_ms > from && gap.start_ms <= to)
    }

    fn participant(&mut self, id: &str, name: Option<String>, is_self: bool) -> Option<u32> {
        let id = clean(id)?;
        let index = match self.participants.iter().position(|entry| entry.id == id) {
            Some(index) => index,
            None if self.participants.len() < MAX_PARTICIPANTS => {
                self.participants.push(MeetingEvidenceParticipant {
                    id,
                    name: None,
                    is_self: false,
                });
                self.participants.len() - 1
            }
            None => return None,
        };
        let entry = &mut self.participants[index];
        if name.is_some() {
            entry.name = name;
        }
        entry.is_self |= is_self;
        Some(index as u32)
    }

    fn record(
        &mut self,
        observation: &SpeakerObservation,
        at: i64,
        platform: MeetingEvidencePlatform,
        browser: bool,
        pauses: &[MeetingEvidenceGap],
    ) {
        if platform != self.platform {
            return self.lose(at);
        }
        if at < self.last_heard_ms || self.rosters.len() + self.cues.len() >= MAX_TRACK_EVENTS {
            return;
        }
        if let Some(gap) = self.gaps.last_mut()
            && gap.end_ms.is_none()
        {
            gap.end_ms = Some(at.max(gap.start_ms));
        } else if at - self.last_heard_ms > READER_LEASE_MS {
            self.gaps.push(MeetingEvidenceGap {
                start_ms: self.last_heard_ms + HEARD_GRACE_MS,
                end_ms: Some(at),
            });
        }

        let rows = &observation.participants;
        let mut participants = Vec::new();
        let mut identified = rows.len() <= MAX_ROSTER_ROWS;
        let mut selves = 0;
        for row in rows.iter().take(MAX_ROSTER_ROWS) {
            let name = row.display_name.as_deref().and_then(clean);
            identified &= name.is_some() && row.is_self.is_some();
            let is_self = row.is_self == Some(true);
            selves += usize::from(is_self);
            match self.participant(&row.participant_id, name, is_self) {
                Some(index) if !participants.contains(&index) => participants.push(index),
                _ => identified = false,
            }
        }
        let count = observation.participant_count;
        let roster = MeetingRosterEvidence {
            at_ms: at,
            complete: observation.roster_complete
                && identified
                && selves == 1
                && count == Some(participants.len() as u32),
            participants,
            count,
        };
        let roster_changed = self.rosters.last().is_none_or(|last| {
            (&last.participants, last.count, last.complete)
                != (&roster.participants, roster.count, roster.complete)
                || self.interrupted(pauses, last.at_ms, at)
        });
        if roster_changed {
            self.rosters.push(roster);
        }

        // Accessibility shows no speaking signal on any app anyone has checked; ignore any it sends.
        if browser && let Some(speaking) = &observation.speaking {
            let last = self.cues.last().cloned();
            let fresh = last
                .as_ref()
                .filter(|last| !self.interrupted(pauses, last.at_ms, at));
            let lit = speaking
                .iter()
                .filter_map(|cue| {
                    let id = cue.participant_id.as_deref()?;
                    let name = cue.display_name.as_deref().and_then(clean);
                    self.participant(id, name, false)
                })
                .collect::<Vec<_>>();
            // While two are lit, whoever was already speaking stays.
            let current = fresh.and_then(|last| last.participant);
            let active = current
                .filter(|participant| lit.contains(participant))
                .or_else(|| lit.first().copied());
            if fresh.is_none_or(|last| last.participant != active) {
                self.cues.push(MeetingCueEvidence {
                    at_ms: at,
                    participant: active,
                });
            }
        }
        self.last_heard_ms = at;
    }
}
