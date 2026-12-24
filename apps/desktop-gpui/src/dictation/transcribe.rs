//! Turns a finished recording into text for dictation with the selected speech-to-text provider.
//! Only a hosted choice, or none, may fall back to the on-device model; audio never leaves for
//! hosted transcription unless that was chosen. Dictionary terms are the only keywords.

use std::{path::Path, sync::Arc};

use desktop_runtime::{CancellationToken, Result, ServiceError};
use speech_interface::batch::Response;
use takeaway_listener2_core::{BatchEvent, BatchParams, BatchProvider, BatchRuntime, run_batch};

use super::preview::PreviewConfig;
use crate::meeting::config::{
    Preferences, ProviderKind, ProviderServices, batch_provider, is_local, normalize_keywords,
};

fn failed(message: impl Into<String>) -> ServiceError {
    ServiceError::Failed(message.into().into())
}

#[derive(Clone, Debug)]
pub struct Target {
    pub provider: BatchProvider,
    pub model: String,
    pub base_url: String,
    pub api_key: String,
    /// Set when the fallback replaced the selected provider, which the "Using a batch
    /// transcription provider" description explains.
    pub replaced: Option<String>,
}

impl Target {
    fn same(&self, other: &Self) -> bool {
        std::mem::discriminant(&self.provider) == std::mem::discriminant(&other.provider)
            && self.model == other.model
    }
}

/// The selected provider as batch transcription sees it.
pub struct Selected {
    pub target: Option<Target>,
    pub label: String,
    /// It can transcribe the spoken languages on this platform.
    pub supported: bool,
    /// An on-device model this platform cannot run.
    pub unavailable_here: bool,
}

/// The batch target choice; `fallback` is hosted transcription or the on-device model, for a
/// hosted choice only.
pub fn choose(selected: Selected, fallback: Option<Target>) -> Result<Target> {
    let use_selected = selected.supported
        || fallback
            .as_ref()
            .zip(selected.target.as_ref())
            .is_some_and(|(fallback, target)| fallback.same(target));
    let target = if use_selected {
        selected.target.clone().or(fallback)
    } else {
        fallback.map(|fallback| Target {
            replaced: Some(format!(
                "{} is not available for batch transcription. Using {} instead.",
                selected.label,
                match fallback.provider {
                    BatchProvider::Takeaway => "Hosted transcription",
                    _ => "Soniqo batch transcription",
                }
            )),
            ..fallback
        })
    };
    target.ok_or_else(|| {
        failed(if selected.target.is_some() && !selected.unavailable_here {
            format!(
                "{} is not available for batch transcription with the selected languages. Choose languages it supports, or configure another speech-to-text provider.",
                selected.label
            )
        } else {
            format!(
                "{} is not available for batch transcription on this platform. Configure a batch-capable speech-to-text provider.",
                selected.label
            )
        })
    })
}

const LOCAL_AVAILABLE: bool = cfg!(all(target_os = "macos", target_arch = "aarch64"));

fn language_provider(provider: &str) -> &str {
    match provider {
        "local_file" => "takeaway",
        "custom" | "cloudflare_workers_ai" => "deepgram",
        "apple_speech" => "apple-speech",
        provider => provider,
    }
}

/// Settings dictation reads when it starts.
pub struct Request {
    pub preferences: Preferences,
}

impl Request {
    pub fn keywords(&self) -> Vec<String> {
        let mut keywords = self
            .preferences
            .strings("personalization_dictionary_terms")
            .unwrap_or_default();
        normalize_keywords(&mut keywords);
        keywords
    }

    pub fn languages(&self) -> Vec<takeaway_language::Language> {
        self.preferences.languages().unwrap_or_default()
    }
}

/// The live preview connection, when the selected provider resolves.
pub async fn preview(services: &ProviderServices, request: &Request) -> Option<PreviewConfig> {
    let connection = services
        .connection(&request.preferences, ProviderKind::Stt, false)
        .await
        .ok()?;
    Some(PreviewConfig {
        provider: connection.provider,
        base_url: connection.base_url,
        api_key: connection.api_key,
        params: speech_interface::ListenParams {
            model: Some(connection.model),
            channels: 1,
            sample_rate: super::recorder::SAMPLE_RATE,
            languages: request.languages(),
            keywords: request.keywords(),
            num_speakers: Some(1),
            ..Default::default()
        },
    })
}

pub(crate) async fn target(services: &ProviderServices, request: &Request) -> Result<Target> {
    let preferences = &request.preferences;
    let provider = preferences.text("current_stt_provider");
    let model = preferences.text("current_stt_model");
    let label = if model.is_empty() && provider.is_empty() {
        "the selected speech-to-text provider".to_owned()
    } else if model.is_empty() {
        provider.clone()
    } else {
        model.clone()
    };
    let unavailable_here = is_local(&provider, &model) && !LOCAL_AVAILABLE;
    let batch = batch_provider(&provider, &model).ok();
    // A person who chose a model or a provider of their own gets that one or its error.
    let hosted = provider.is_empty() || (provider == "takeaway" && !is_local(&provider, &model));
    let target = match (&batch, unavailable_here) {
        (Some(batch), false) => match services
            .connection(preferences, ProviderKind::Stt, true)
            .await
        {
            Ok(connection) => Some(Target {
                provider: batch.clone(),
                model: connection.model,
                base_url: connection.base_url,
                api_key: connection.api_key,
                replaced: None,
            }),
            Err(_) if hosted => None,
            Err(error) => return Err(error),
        },
        _ => None,
    };
    let supported = target.is_some()
        && takeaway_listener2_core::is_supported_languages_batch(
            language_provider(&provider),
            Some(&model),
            &request.languages(),
        )
        .unwrap_or(true);
    let cloud = if hosted {
        (services.cloud)().await.ok()
    } else {
        None
    }
    .filter(|access| access.speech && !access.access_token.is_empty());
    let fallback = match cloud {
        Some(access) => Some(Target {
            provider: BatchProvider::Takeaway,
            model: "cloud".into(),
            base_url: format!("{}/stt", services.api_url.trim_end_matches('/')),
            api_key: access.access_token,
            replaced: None,
        }),
        None if hosted && LOCAL_AVAILABLE => Some(Target {
            provider: BatchProvider::Soniqo,
            model: "soniqo-parakeet-batch".into(),
            base_url: "soniqo://local".into(),
            api_key: String::new(),
            replaced: None,
        }),
        None => None,
    };
    choose(
        Selected {
            target,
            label,
            supported,
            unavailable_here,
        },
        fallback,
    )
}

struct Batch(CancellationToken);

impl BatchRuntime for Batch {
    fn emit(&self, _: BatchEvent) {}
    fn is_cancelled(&self) -> bool {
        self.0.is_cancelled()
    }
}

pub async fn transcribe(
    services: &ProviderServices,
    request: &Request,
    owner: &str,
    path: &Path,
    cancellation: CancellationToken,
) -> Result<String> {
    let target = target(services, request).await?;
    let params = BatchParams {
        session_id: owner.into(),
        provider: target.provider,
        file_path: path
            .to_str()
            .ok_or_else(|| failed("Audio path is not valid UTF-8."))?
            .into(),
        model: Some(target.model),
        base_url: target.base_url,
        api_key: target.api_key,
        languages: request.languages(),
        keywords: request.keywords(),
        num_speakers: Some(1),
        min_speakers: None,
        max_speakers: None,
        known_speakers: Vec::new(),
        trim_pauses: false,
    };
    // A long dictation outlives one token: its segments and checks ask for fresh ones.
    let run = takeaway_listener2_core::FRESH_TOKEN.scope(
        crate::meeting::hosted::fresh_tokens(services.clone()).await,
        run_batch(Arc::new(Batch(cancellation.clone())), params),
    );
    let output = tokio::select! {
        _ = cancellation.cancelled() => return Err(ServiceError::Cancelled),
        result = run => {
            result.map_err(|error| failed(error.to_string()))?
        }
    };
    Ok(text(&output.response))
}

/// The recording's words in spoken order as one line.
pub fn text(response: &Response) -> String {
    let mut words: Vec<_> = response
        .results
        .channels
        .iter()
        .filter_map(|channel| channel.alternatives.first())
        .flat_map(|alternative| alternative.words.iter())
        .collect();
    words.sort_by(|a, b| a.start.total_cmp(&b.start));
    words
        .iter()
        .map(|word| word.punctuated_word.as_deref().unwrap_or(&word.word))
        .collect::<Vec<_>>()
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_hosted_dictation_whose_token_runs_out_mid_job_asks_the_account_again() {
        use serde_json::json;
        use wiremock::matchers::{method, path, path_regex};
        let dir = tempfile::tempdir().unwrap();
        let (runtime, ready) = desktop_runtime::RuntimeHandle::start(desktop_runtime::Profile {
            database: dir.path().join("db.sqlite"),
        })
        .unwrap();
        ready.receive().await.unwrap();
        for (id, value) in [
            ("current_stt_provider", json!("takeaway")),
            ("current_stt_model", json!("cloud")),
        ] {
            runtime
                .submit(move |services| async move {
                    services
                        .executor
                        .execute(
                            "INSERT OR REPLACE INTO app_settings (id, value_json) VALUES (?, ?)"
                                .into(),
                            vec![json!(id), json!(value.to_string())],
                        )
                        .await
                        .map_err(crate::meeting::model::failure)?;
                    Ok(())
                })
                .unwrap()
                .receive()
                .await
                .unwrap();
        }
        let server = wiremock::MockServer::start().await;
        // The token the job goes in with has run out by its first check; any later one works.
        let submitted = Arc::new(std::sync::Mutex::new(String::new()));
        struct Submit(Arc<std::sync::Mutex<String>>);
        impl wiremock::Respond for Submit {
            fn respond(&self, request: &wiremock::Request) -> wiremock::ResponseTemplate {
                *self.0.lock().unwrap() = request
                    .headers
                    .get("authorization")
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or_default()
                    .to_owned();
                wiremock::ResponseTemplate::new(202).set_body_json(json!({ "id": "chunk_d" }))
            }
        }
        struct Check(Arc<std::sync::Mutex<String>>);
        impl wiremock::Respond for Check {
            fn respond(&self, request: &wiremock::Request) -> wiremock::ResponseTemplate {
                let token = request
                    .headers
                    .get("authorization")
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or_default();
                if token == *self.0.lock().unwrap() {
                    return wiremock::ResponseTemplate::new(401).set_body_string("sign in again");
                }
                wiremock::ResponseTemplate::new(200).set_body_json(json!({
                    "metadata": {},
                    "results": { "channels": [{ "alternatives": [{
                        "transcript": "hello", "confidence": 1.0,
                        "words": [{ "word": "hello", "start": 0.0, "end": 0.2, "confidence": 1.0 }]
                    }] }] }
                }))
            }
        }
        wiremock::Mock::given(method("POST"))
            .and(path("/stt/jobs"))
            .respond_with(Submit(submitted.clone()))
            .mount(&server)
            .await;
        wiremock::Mock::given(method("GET"))
            .and(path_regex("^/stt/jobs/.+"))
            .respond_with(Check(submitted))
            .mount(&server)
            .await;
        // Each ask of the account hands out the next token.
        let issued = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let services = ProviderServices {
            runtime: runtime.clone(),
            api_url: server.uri(),
            cloud: Arc::new(move || {
                let n = issued.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Box::pin(async move {
                    Ok(crate::meeting::config::CloudAccess {
                        access_token: format!("token-{n}"),
                        user_id: "owner".into(),
                        speech: true,
                        language: true,
                    })
                })
            }),
            local: Arc::new(|_| Box::pin(async { Ok(String::new()) })),
            on_device: Arc::new(|| Box::pin(async { Default::default() })),
            secret: Arc::new(|_, _| Box::pin(async { Ok(None) })),
            secret_write: Arc::new(|_, _, _| Box::pin(async { Ok(()) })),
        };
        let audio = dir.path().join("dictation.wav");
        let mut writer = hound::WavWriter::create(
            &audio,
            hound::WavSpec {
                channels: 1,
                sample_rate: 16_000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        for i in 0..16_000 {
            let t = i as f32 / 16_000.0;
            writer
                .write_sample((8000.0 * (t * 220.0 * std::f32::consts::TAU).sin()) as i16)
                .unwrap();
        }
        writer.finalize().unwrap();
        let request = Request {
            preferences: crate::meeting::config::preferences(&runtime).await.unwrap(),
        };
        let text = transcribe(
            &services,
            &request,
            "owner",
            &audio,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(text, "hello");
    }

    #[test]
    fn a_chosen_model_or_own_key_never_sends_audio_to_hosted_transcription() {
        use serde_json::json;
        futures::executor::block_on(async {
            let dir = tempfile::tempdir().unwrap();
            let (runtime, ready) =
                desktop_runtime::RuntimeHandle::start(desktop_runtime::Profile {
                    database: dir.path().join("own.sqlite"),
                })
                .unwrap();
            ready.receive().await.unwrap();
            let services = ProviderServices {
                runtime: runtime.clone(),
                api_url: "http://127.0.0.1:9".into(),
                cloud: Arc::new(|| {
                    Box::pin(async {
                        Ok(crate::meeting::config::CloudAccess {
                            access_token: "token".into(),
                            user_id: "owner".into(),
                            speech: true,
                            language: true,
                        })
                    })
                }),
                local: Arc::new(|model: crate::meeting::config::LocalRequest| {
                    Box::pin(async move {
                        if model.model.contains("parakeet") {
                            Ok("soniqo://local".into())
                        } else {
                            Err(failed("Download the model"))
                        }
                    })
                }),
                on_device: Arc::new(|| Box::pin(async { Default::default() })),
                secret: Arc::new(|_, _| Box::pin(async { Ok(None) })),
                secret_write: Arc::new(|_, _, _| Box::pin(async { Ok(()) })),
            };
            // An own key that is missing, a model that is not there, a language it lacks.
            for (provider, model, languages, message) in [
                ("deepgram", "nova-3", r#"["en"]"#, "API key"),
                (
                    "takeaway",
                    "soniqo-qwen3-small",
                    r#"["en"]"#,
                    "Download the model",
                ),
                (
                    "takeaway",
                    "soniqo-parakeet-batch",
                    r#"["hi"]"#,
                    "not available",
                ),
            ] {
                for (id, value) in [
                    ("current_stt_provider", json!(provider).to_string()),
                    ("current_stt_model", json!(model).to_string()),
                    ("spoken_languages", json!(languages).to_string()),
                ] {
                    runtime
                        .submit(move |services| async move {
                            services
                                .executor
                                .execute(
                                    "INSERT OR REPLACE INTO app_settings (id, value_json) VALUES (?, ?)".into(),
                                    vec![json!(id), json!(value)],
                                )
                                .await
                                .map_err(crate::meeting::model::failure)
                        })
                        .unwrap()
                        .receive()
                        .await
                        .unwrap();
                }
                let request = Request {
                    preferences: crate::meeting::config::preferences(&runtime).await.unwrap(),
                };
                let error = super::target(&services, &request).await.unwrap_err();
                if LOCAL_AVAILABLE || provider == "deepgram" {
                    assert!(error.to_string().contains(message), "{model}: {error}");
                }
            }
            runtime.shutdown().await.unwrap();
        });
    }

    fn target(provider: BatchProvider, model: &str) -> Target {
        Target {
            provider,
            model: model.into(),
            base_url: "https://example.test".into(),
            api_key: "key".into(),
            replaced: None,
        }
    }

    fn selected(target: Option<Target>, supported: bool) -> Selected {
        Selected {
            target,
            label: "nova-3".into(),
            supported,
            unavailable_here: false,
        }
    }

    #[test]
    fn the_selected_provider_is_used_only_when_it_supports_the_languages() {
        let deepgram = target(BatchProvider::Deepgram, "nova-3");
        let cloud = target(BatchProvider::Takeaway, "cloud");
        let model = |target: Result<Target>| target.unwrap().model;
        assert_eq!(
            model(choose(
                selected(Some(deepgram.clone()), true),
                Some(cloud.clone())
            )),
            "nova-3"
        );
        let replaced =
            choose(selected(Some(deepgram.clone()), false), Some(cloud.clone())).unwrap();
        assert_eq!(replaced.model, "cloud");
        assert_eq!(
            replaced.replaced.as_deref(),
            Some(
                "nova-3 is not available for batch transcription. Using Hosted transcription instead."
            )
        );
        assert_eq!(model(choose(selected(None, false), Some(cloud))), "cloud");
        let error = choose(selected(Some(deepgram), false), None).unwrap_err();
        assert!(error.to_string().contains(
            "nova-3 is not available for batch transcription with the selected languages"
        ));
        let mut local = selected(Some(target(BatchProvider::Soniqo, "soniqo-x")), false);
        local.unavailable_here = true;
        assert!(
            choose(local, None)
                .unwrap_err()
                .to_string()
                .contains("on this platform")
        );
    }

    #[test]
    fn words_are_joined_in_spoken_order() {
        let response: Response = serde_json::from_value(serde_json::json!({
            "metadata": {},
            "results": {"channels": [{"alternatives": [{
                "transcript": "",
                "confidence": 1.0,
                "words": [
                    {"word": "world", "punctuated_word": "world.", "start": 0.6, "end": 0.9, "confidence": 1.0, "speaker": null},
                    {"word": "hello", "punctuated_word": "Hello", "start": 0.1, "end": 0.5, "confidence": 1.0, "speaker": null},
                    {"word": " ", "start": 0.55, "end": 0.56, "confidence": 1.0, "speaker": null}
                ]
            }]}]}
        }))
        .unwrap();
        assert_eq!(text(&response), "Hello world.");
    }
}
