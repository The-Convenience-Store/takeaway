mod adapter;
mod batch;
mod error;
mod error_detection;
mod http_client;
mod live;
#[cfg(feature = "local")]
mod local_apple_speech_live;
#[cfg(feature = "local")]
mod local_soniqo_live;
pub(crate) mod polling;
mod providers;

#[cfg(test)]
pub(crate) mod test_utils;

pub use error_detection::ProviderError;
pub use providers::{Auth, Provider, is_meta_model};
use speech_interface::ListenParams;

#[cfg(feature = "local")]
pub use adapter::StreamingBatchConfig;
pub use adapter::deepgram::DeepgramModel;
pub use adapter::soniox::SonioxModel;
pub use adapter::{
    AdapterKind, AlebexAdapter, AmazonBedrockAdapter, AquaVoiceAdapter, ArgmaxAdapter,
    AssemblyAIAdapter, AwsTranscribeAdapter, AzureSpeechAdapter, BatchSttAdapter, BatchUploadLimit,
    CallbackResult, CallbackSttAdapter, CartesiaAdapter, CohereAdapter, DashScopeAdapter,
    DashScopeStreamingAdapter, DeepgramAdapter, DeepgramFluxAdapter, ElevenLabsAdapter,
    FireworksAdapter, GladiaAdapter, GoogleCloudAdapter, GoogleGenerativeAiAdapter, GradiumAdapter,
    GroqAdapter, InworldAdapter, LanguageQuality, LanguageSupport, MetaAdapter, MistralAdapter,
    ModulateAdapter, NariAdapter, NvidiaAdapter, OpenAIAdapter, OpenRouterAdapter, PyannoteAdapter,
    RealtimeSttAdapter, RevAiAdapter, SiliconFlowAdapter, SmallestAIAdapter, SonioxAdapter,
    SpeechmaticsAdapter, TakeawayAdapter, TogetherAdapter, WhisperCppAdapter, WisprFlowAdapter,
    XaiAdapter, ZaiAdapter, append_provider_param, documented_language_codes_batch,
    documented_language_codes_live, is_local_host, is_takeaway_proxy, normalize_languages,
    set_takeaway_api_host,
};
pub use adapter::{StreamingBatchEvent, StreamingBatchStream};

pub use batch::{BatchClient, BatchClientBuilder};
pub use error::Error;
pub use live::{
    DualHandle, FinalizeHandle, ListenClient, ListenClientBuilder, ListenClientDual,
    ListenClientDualInput, ListenClientInput,
};
pub use takeaway_ws_client;

pub(crate) fn log_provider_failure(
    provider: &'static str,
    error_type: &str,
    error_code: Option<&str>,
    message: &str,
) {
    let safe_error_type = error_type
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"_.-/".contains(&byte))
        .then_some(error_type)
        .filter(|value| value.len() <= 64)
        .unwrap_or("provider_error");
    let safe_error_code = error_code
        .filter(|value| value.len() <= 64)
        .filter(|value| {
            value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_.-/".contains(&byte))
        })
        .unwrap_or("unknown");

    if takeaway_user_error::is_user_error_text(message) {
        tracing::warn!(
            takeaway.stt.provider.name = provider,
            error.type = safe_error_type,
            error.code = safe_error_code,
            "provider_request_rejected"
        );
    } else {
        tracing::error!(
            takeaway.stt.provider.name = provider,
            error.type = safe_error_type,
            error.code = safe_error_code,
            "provider_request_failed"
        );
    }
}

#[cfg(feature = "local")]
pub use local_apple_speech_live::{
    LocalAppleSpeechLiveClient, LocalAppleSpeechLiveError, LocalAppleSpeechLiveHandle,
    LocalAppleSpeechLiveStream,
};
#[cfg(feature = "local")]
pub use local_soniqo_live::{
    LocalSoniqoLiveClient, LocalSoniqoLiveError, LocalSoniqoLiveHandle, LocalSoniqoLiveStream,
};

pub fn normalize_listen_params(mut params: ListenParams) -> ListenParams {
    params.languages = adapter::normalize_languages(&params.languages);
    params
}
