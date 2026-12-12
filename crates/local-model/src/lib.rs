pub use takeaway_transcribe_soniqo::SoniqoModel;
pub use takeaway_transcribe_speechanalyzer::AppleSpeechModel;

/// An on-device transcription model. Both engines download and run through their own bridges.
#[derive(Debug, Clone, Eq, Hash, PartialEq)]
pub enum LocalModel {
    Soniqo(SoniqoModel),
    AppleSpeech(AppleSpeechModel),
}

impl std::fmt::Display for LocalModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LocalModel::Soniqo(model) => write!(f, "{model}"),
            LocalModel::AppleSpeech(model) => write!(f, "{model}"),
        }
    }
}

impl LocalModel {
    pub fn cli_name(&self) -> &'static str {
        match self {
            LocalModel::Soniqo(model) => model.as_str(),
            LocalModel::AppleSpeech(model) => model.as_str(),
        }
    }

    pub fn display_name(&self) -> String {
        match self {
            LocalModel::Soniqo(model) => model.display_name().to_string(),
            LocalModel::AppleSpeech(model) => model.display_name().to_string(),
        }
    }

    pub fn description(&self) -> String {
        match self {
            LocalModel::Soniqo(model) => model.description().to_string(),
            LocalModel::AppleSpeech(model) => model.description().to_string(),
        }
    }

    pub fn is_available_on_current_platform(&self) -> bool {
        match self {
            LocalModel::Soniqo(model) => model.is_available_on_current_platform(),
            LocalModel::AppleSpeech(model) => model.is_available_on_current_platform(),
        }
    }
}
