mod batch;
mod error;
mod events;
mod runtime;
mod subtitle;

pub use batch::{
    BatchParams, BatchProvider, BatchRunMode, BatchRunOutput, KnownSpeaker,
    expects_progressive_batch, run_batch, uses_local_diarization,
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

pub fn is_supported_languages_live(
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

        return Ok(model.supports_live_on_current_platform() && model.supports_languages(languages));
    }

    if provider == "apple-speech" {
        let model = model
            .ok_or_else(|| "missing_model: apple-speech".to_string())?
            .parse::<takeaway_transcribe_speechanalyzer::AppleSpeechModel>()
            .map_err(|e| e.to_string())?;

        return Ok(model.supports_live_on_current_platform() && model.supports_languages(languages));
    }

    if is_takeaway_provider(provider)
        && let Some(model) = model
        && model != "cloud"
    {
        if let Ok(model) = model.parse::<takeaway_transcribe_soniqo::SoniqoModel>() {
            return Ok(
                model.supports_live_on_current_platform() && model.supports_languages(languages)
            );
        }

        if let Ok(model) = model.parse::<takeaway_transcribe_speechanalyzer::AppleSpeechModel>() {
            return Ok(
                model.supports_live_on_current_platform() && model.supports_languages(languages)
            );
        }

        if model.starts_with("whisper-") {
            return Ok(false);
        }
    }

    let adapter_provider = if is_takeaway_provider(provider) {
        "takeaway"
    } else {
        provider
    };
    let adapter_kind = AdapterKind::from_str(adapter_provider)
        .map_err(|_| format!("unknown_provider: {}", provider))?;

    Ok(adapter_kind.is_supported_languages_live(languages, model))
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

pub fn suggest_providers_for_languages_live(
    languages: &[takeaway_language::Language],
) -> Vec<String> {
    let all_providers = [
        AdapterKind::Argmax,
        AdapterKind::Soniox,
        AdapterKind::Fireworks,
        AdapterKind::Deepgram,
        AdapterKind::AssemblyAI,
        AdapterKind::OpenAI,
        AdapterKind::Gladia,
        AdapterKind::ElevenLabs,
        AdapterKind::DashScope,
        AdapterKind::Mistral,
        AdapterKind::Meta,
        AdapterKind::Xai,
        AdapterKind::Nari,
        AdapterKind::SmallestAI,
        AdapterKind::WisprFlow,
        AdapterKind::GoogleGenerativeAi,
    ];

    let mut with_support: Vec<_> = all_providers
        .iter()
        .map(|kind| {
            let support = kind.language_support_live(languages, None);
            (*kind, support)
        })
        .filter(|(_, support)| support.is_supported())
        .collect();

    with_support.sort_by(|(_, s1), (_, s2)| s2.cmp(s1));

    with_support
        .into_iter()
        .map(|(kind, _)| kind.to_string())
        .collect()
}

pub fn suggest_providers_for_languages_batch(
    languages: &[takeaway_language::Language],
) -> Vec<String> {
    let all_providers = [
        AdapterKind::Argmax,
        AdapterKind::Soniox,
        AdapterKind::Fireworks,
        AdapterKind::Deepgram,
        AdapterKind::AssemblyAI,
        AdapterKind::OpenAI,
        AdapterKind::OpenRouter,
        AdapterKind::SiliconFlow,
        AdapterKind::Zai,
        AdapterKind::Gladia,
        AdapterKind::ElevenLabs,
        AdapterKind::DashScope,
        AdapterKind::Mistral,
        AdapterKind::Meta,
        AdapterKind::Cohere,
        AdapterKind::AwsTranscribe,
        AdapterKind::AzureSpeech,
        AdapterKind::GoogleCloud,
        AdapterKind::GoogleGenerativeAi,
        AdapterKind::Groq,
        AdapterKind::RevAi,
        AdapterKind::Speechmatics,
        AdapterKind::Together,
        AdapterKind::Xai,
        AdapterKind::SmallestAI,
        AdapterKind::WisprFlow,
    ];

    let mut with_support: Vec<_> = all_providers
        .iter()
        .map(|kind| {
            let support = kind.language_support_batch(languages, None);
            (*kind, support)
        })
        .filter(|(_, support)| support.is_supported())
        .collect();

    with_support.sort_by(|(_, s1), (_, s2)| s2.cmp(s1));

    with_support
        .into_iter()
        .map(|(kind, _)| kind.to_string())
        .collect()
}

pub fn list_documented_language_codes_batch() -> Vec<String> {
    speech_client::documented_language_codes_batch()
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
    fn live_language_support_by_provider_and_model() {
        let cases: &[(&str, &str, &[&str], bool)] = &[
            ("takeaway", "soniqo-parakeet-streaming", &["ko"], false),
            (
                "takeaway",
                "soniqo-parakeet-streaming",
                &["fr"],
                cfg!(all(target_os = "macos", target_arch = "aarch64")),
            ),
            ("takeaway", "cloud", &["ko"], true),
            ("takeaway", "cloud", &["ko"], true),
        ];

        for (provider, model, language_codes, expected) in cases {
            let languages = language_codes
                .iter()
                .map(|language| language.parse().unwrap())
                .collect::<Vec<_>>();
            assert_eq!(
                is_supported_languages_live(provider, Some(model), &languages).unwrap(),
                *expected,
                "{provider}/{model}"
            );
        }
    }

    #[test]
    fn meta_is_suggested_for_documented_languages() {
        let english = vec!["en-US".parse().unwrap()];
        let swahili = vec!["sw".parse().unwrap()];

        assert!(suggest_providers_for_languages_live(&english).contains(&"meta".to_string()));
        assert!(!suggest_providers_for_languages_live(&swahili).contains(&"meta".to_string()));
        assert!(suggest_providers_for_languages_batch(&english).contains(&"meta".to_string()));
        assert!(!suggest_providers_for_languages_batch(&swahili).contains(&"meta".to_string()));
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

        assert!(
            is_supported_languages_live("apple-speech", Some("apple-speech"), &korean).unwrap()
        );
        assert!(
            !is_supported_languages_live("apple-speech", Some("apple-speech"), &hindi).unwrap()
        );

        // Local models are surfaced under the Takeaway provider in settings.
        assert!(is_supported_languages_live("takeaway", Some("apple-speech"), &korean).unwrap());
        assert!(!is_supported_languages_live("takeaway", Some("apple-speech"), &hindi).unwrap());
        assert!(is_supported_languages_batch("takeaway", Some("apple-speech"), &korean).unwrap());
        assert!(!is_supported_languages_batch("takeaway", Some("apple-speech"), &hindi).unwrap());
    }
}
