//! Builds without call evidence (the phone apps): nothing records it, so nobody is named from it.

use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum Never {}

/// Cannot be made here, so every list of it stays empty.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MeetingSpeakerEvidence {
    pub(crate) started_at_ms: i64,
    pub(crate) ended_at_ms: Option<i64>,
    never: Never,
}

impl MeetingSpeakerEvidence {
    pub(crate) fn voice_at(&self, _: i64, _: Option<i32>) -> VoiceKey {
        match self.never {}
    }

    pub(crate) fn name_voices(&self, _: &[VoiceWord]) -> HashMap<VoiceKey, NamedVoice> {
        match self.never {}
    }

    pub(crate) fn group_call_at(&self, _: i64) -> bool {
        match self.never {}
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct VoiceKey;

#[allow(dead_code)]
pub(crate) struct VoiceWord {
    pub voice: VoiceKey,
    pub start_ms: i64,
    pub end_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NamedVoice {
    pub name: String,
    pub one_on_one: bool,
}

pub(crate) fn parse_meeting_evidence(_: &serde_json::Value) -> Vec<MeetingSpeakerEvidence> {
    Vec::new()
}

pub(crate) fn deserialize_meeting_evidence<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<MeetingSpeakerEvidence>, D::Error> {
    <serde::de::IgnoredAny as serde::Deserialize>::deserialize(deserializer)?;
    Ok(Vec::new())
}
