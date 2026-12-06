mod batch;
mod live;

use super::{LanguageQuality, LanguageSupport};

const STT_PROXY_PROVIDER_NAME: &str = "takeaway";

#[derive(Clone, Default)]
pub struct TakeawayAdapter;

impl TakeawayAdapter {
    pub fn language_support_live(
        languages: &[takeaway_language::Language],
        model: Option<&str>,
    ) -> LanguageSupport {
        match soniqo_language_support(languages, model, true) {
            Some(support) => support,
            None => LanguageSupport::Supported {
                quality: LanguageQuality::NoData,
            },
        }
    }

    pub fn is_supported_languages_live(
        languages: &[takeaway_language::Language],
        model: Option<&str>,
    ) -> bool {
        Self::language_support_live(languages, model).is_supported()
    }

    pub fn language_support_batch(
        languages: &[takeaway_language::Language],
        model: Option<&str>,
    ) -> LanguageSupport {
        match soniqo_language_support(languages, model, false) {
            Some(support) => support,
            None => LanguageSupport::Supported {
                quality: LanguageQuality::NoData,
            },
        }
    }

    pub fn is_supported_languages_batch(
        languages: &[takeaway_language::Language],
        model: Option<&str>,
    ) -> bool {
        Self::language_support_batch(languages, model).is_supported()
    }
}

fn soniqo_language_support(
    languages: &[takeaway_language::Language],
    model: Option<&str>,
    live: bool,
) -> Option<LanguageSupport> {
    let model = model?;

    match model {
        "soniqo-parakeet-streaming" => Some(parakeet_language_support(languages)),
        "soniqo-parakeet-batch" => Some(if live {
            LanguageSupport::NotSupported
        } else {
            parakeet_language_support(languages)
        }),
        model if model.starts_with("soniqo-") => Some(if live {
            LanguageSupport::NotSupported
        } else {
            LanguageSupport::Supported {
                quality: LanguageQuality::NoData,
            }
        }),
        _ => None,
    }
}

fn parakeet_language_support(languages: &[takeaway_language::Language]) -> LanguageSupport {
    if languages
        .iter()
        .all(takeaway_language::is_parakeet_tdt_v3_language)
    {
        LanguageSupport::Supported {
            quality: LanguageQuality::NoData,
        }
    } else {
        LanguageSupport::NotSupported
    }
}
