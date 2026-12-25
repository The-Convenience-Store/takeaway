//! What went wrong with a hosted recording, as `apps/takeaway-api/contract/transcription.json`
//! lists it. The app decides whether to retry from this, never from an error's words.

use crate::error::Error;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranscriptionErrorKind {
    BadRequest,
    /// The hosted API's 410: past the free re-run limit. Only a real, paid Retranscribe gets
    /// past it, never sending the same again.
    RerunLimit,
    SignedOut,
    /// The person's own service refused their key: waits like a sign-out, yet counts as a try.
    KeyRefused,
    OutOfHours,
    Paused,
    RejectedFormat,
    TooLong,
    RateLimited,
    ProviderDown,
    NoRoute,
    /// The server was never reached, so nothing was sent or billed.
    Offline,
    Other,
}

impl TranscriptionErrorKind {
    /// The server's `kind`, or the one the contract gives the status alone.
    pub fn from_response(status: u16, body: &str) -> Self {
        // Every 410 is the re-run limit, also from a Worker deployed before it said rerun_limit.
        if status == 410 {
            return Self::RerunLimit;
        }
        #[derive(serde::Deserialize)]
        struct Body {
            kind: TranscriptionErrorKind,
        }
        if let Ok(Body { kind }) = serde_json::from_str::<Body>(body) {
            return kind;
        }
        match status {
            400 | 411 => Self::BadRequest,
            401 | 403 => Self::SignedOut,
            402 => Self::OutOfHours,
            413 | 422 => Self::TooLong,
            415 => Self::RejectedFormat,
            429 => Self::RateLimited,
            502 | 503 => Self::ProviderDown,
            _ => Self::Other,
        }
    }

    /// Whether sending the same piece again can work without the person doing anything.
    pub fn retries(self) -> bool {
        matches!(
            self,
            Self::Paused | Self::RateLimited | Self::ProviderDown | Self::NoRoute | Self::Offline
        )
    }
}

impl Error {
    /// The request broke after connecting, so the service may already have the audio.
    pub fn cut_mid_send(&self) -> bool {
        let cut = |error: &reqwest::Error| {
            error.is_request() && !error.is_connect() && !error.is_timeout()
        };
        match self {
            Self::Http(error) => cut(error),
            Self::HttpMiddleware(reqwest_middleware::Error::Reqwest(error)) => cut(error),
            _ => false,
        }
    }

    /// The contract's kind for this error.
    pub fn transcription_kind(&self) -> TranscriptionErrorKind {
        // A request that never got an answer: no connection, too slow, or cut mid-upload.
        let unreached = |error: &reqwest::Error| error.is_request() || error.is_timeout();
        match self {
            Self::UnexpectedStatus { status, body } => {
                TranscriptionErrorKind::from_response(status.as_u16(), body)
            }
            Self::ProviderFailure {
                status: Some(status),
                ..
            } => TranscriptionErrorKind::from_response(status.as_u16(), ""),
            Self::Http(error) if unreached(error) => TranscriptionErrorKind::Offline,
            Self::HttpMiddleware(reqwest_middleware::Error::Reqwest(error)) if unreached(error) => {
                TranscriptionErrorKind::Offline
            }
            _ => TranscriptionErrorKind::Other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Contract {
        max_upload_bytes: u64,
        errors: Vec<Listed>,
    }

    #[derive(serde::Deserialize)]
    struct Listed {
        status: u16,
        kind: TranscriptionErrorKind,
        retry: bool,
    }

    fn contract() -> Contract {
        serde_json::from_str(include_str!(
            "../../../apps/takeaway-api/contract/transcription.json"
        ))
        .unwrap()
    }

    #[test]
    fn a_410_is_the_rerun_limit_even_from_a_worker_before_it_said_so() {
        // A Worker deployed before rerun_limit still sends bad_request with its 410.
        assert_eq!(
            TranscriptionErrorKind::from_response(410, r#"{"kind":"bad_request"}"#),
            TranscriptionErrorKind::RerunLimit
        );
        assert_eq!(
            TranscriptionErrorKind::from_response(400, r#"{"kind":"bad_request"}"#),
            TranscriptionErrorKind::BadRequest
        );
    }

    #[test]
    fn reads_every_error_the_contract_lists_and_retries_as_it_says() {
        for listed in contract().errors {
            let body = format!(
                r#"{{"kind":"{}","message":"whatever words"}}"#,
                listed_kind_name(listed.kind)
            );
            let kind = TranscriptionErrorKind::from_response(listed.status, &body);
            assert_eq!(kind, listed.kind, "{} {body}", listed.status);
            assert_eq!(kind.retries(), listed.retry, "{:?}", listed.kind);
        }
    }

    #[test]
    fn a_status_alone_gives_the_first_kind_the_contract_lists_for_it() {
        let contract = contract();
        for listed in &contract.errors {
            let first = contract
                .errors
                .iter()
                .find(|other| other.status == listed.status)
                .unwrap();
            assert_eq!(
                TranscriptionErrorKind::from_response(listed.status, "plain words"),
                first.kind
            );
        }
    }

    #[test]
    fn the_upload_limit_matches_the_servers() {
        let limit = crate::AdapterKind::Takeaway
            .batch_upload_limit(None)
            .unwrap();
        assert_eq!(limit.max_bytes, contract().max_upload_bytes);
    }

    fn listed_kind_name(kind: TranscriptionErrorKind) -> String {
        let debug = format!("{kind:?}");
        let mut name = String::new();
        for (i, c) in debug.chars().enumerate() {
            if c.is_uppercase() && i > 0 {
                name.push('_');
            }
            name.push(c.to_ascii_lowercase());
        }
        name
    }
}
