mod batch;
mod error;
mod events;
mod runtime;
mod subtitle;

pub use batch::{
    BatchParams, BatchProvider, BatchRunMode, BatchRunOutput, FRESH_TOKEN, KnownSpeaker,
    MEETING_PIECE, RETRANSCRIBE, TokenSource, expects_progressive_batch, run_batch,
    uses_local_diarization,
};
pub use error::*;
pub use events::*;
pub use runtime::*;
pub use subtitle::*;

use std::str::FromStr;

use speech_client::AdapterKind;

fn is_takeaway_provider(provider: &str) -> bool {
    matches!(provider, "takeaway")
}

pub fn is_supported_languages_batch(
    provider: &str,
    model: Option<&str>,
    languages: &[takeaway_language::Language],
) -> std::result::Result<bool, String> {
    if provider == "custom" {
        return Ok(true);
    }

    if provider == "soniqo" {
        let model = model
            .ok_or_else(|| "missing_model: soniqo".to_string())?
            .parse::<takeaway_transcribe_soniqo::SoniqoModel>()
            .map_err(|e| e.to_string())?;

        return Ok(model.supports_languages(languages));
    }

    if provider == "apple-speech" {
        let model = model
            .ok_or_else(|| "missing_model: apple-speech".to_string())?
            .parse::<takeaway_transcribe_speechanalyzer::AppleSpeechModel>()
            .map_err(|e| e.to_string())?;

        return Ok(model.supports_languages(languages));
    }

    if is_takeaway_provider(provider) {
        if let Some(model) = model.and_then(|model| {
            model
                .parse::<takeaway_transcribe_soniqo::SoniqoModel>()
                .ok()
        }) {
            return Ok(model.supports_languages(languages));
        }

        if let Some(model) = model.and_then(|model| {
            model
                .parse::<takeaway_transcribe_speechanalyzer::AppleSpeechModel>()
                .ok()
        }) {
            return Ok(model.supports_languages(languages));
        }

        return Ok(true);
    }

    let adapter_kind =
        AdapterKind::from_str(provider).map_err(|_| format!("unknown_provider: {}", provider))?;

    Ok(adapter_kind.is_supported_languages_batch(languages, model))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_language_support_by_provider_and_model() {
        let cases: &[(&str, &str, &[&str], bool)] = &[
            ("soniqo", "soniqo-parakeet-batch", &["fr"], true),
            ("takeaway", "soniqo-parakeet-batch", &["ko"], false),
            ("soniqo", "soniqo-omnilingual", &["fr"], true),
            ("takeaway", "cloud", &["fr"], true),
            ("mistral", "voxtral-mini-2602", &["de-DE", "en-US"], true),
            ("takeaway", "cloud", &["ko"], true),
        ];

        for (provider, model, language_codes, expected) in cases {
            let languages = language_codes
                .iter()
                .map(|language| language.parse().unwrap())
                .collect::<Vec<_>>();
            assert_eq!(
                is_supported_languages_batch(provider, Some(model), &languages).unwrap(),
                *expected,
                "{provider}/{model}"
            );
        }
    }

    #[test]
    fn apple_speech_language_support_reflects_installed_framework() {
        // Drives the settings warning that names unsupported spoken languages.
        let available = takeaway_transcribe_speechanalyzer::availability()
            .is_ok_and(|value| value.status == "available");
        if !available {
            return;
        }

        let korean = vec!["ko".parse().unwrap()];
        let hindi = vec!["hi".parse().unwrap()];
        // Which languages Apple Speech can use depends on what this Mac has added in
        // System Settings, so only run where Korean is on and Hindi is off.
        let apple = takeaway_transcribe_speechanalyzer::AppleSpeechModel::Default;
        if !apple.supports_language(&korean[0]) || apple.supports_language(&hindi[0]) {
            return;
        }

        // Local models are surfaced under the Takeaway provider in settings.
        assert!(is_supported_languages_batch("takeaway", Some("apple-speech"), &korean).unwrap());
        assert!(!is_supported_languages_batch("takeaway", Some("apple-speech"), &hindi).unwrap());
    }
}
