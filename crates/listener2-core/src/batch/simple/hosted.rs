//! Everything the batch layer does differently for Takeaway's own hosted API, in the order a
//! piece meets it. The app's whole hosted path, top to bottom:
//!
//! 1. `meeting::upload` / `meeting::recovery` (desktop) hand a recording or chunk to `run_batch`.
//! 2. Here: a piece that isn't plain MP3 or WAV, or has more than one channel, is re-encoded to
//!    mono MP3 (`segments`), and each upload is named by its bytes' digest (`name`).
//! 3. `speech_client`'s Takeaway adapter submits it to `/stt/jobs` and polls until it ends.
//! 4. The Worker (`apps/takeaway-api`) holds, runs and bills it once per name.
//! 5. A failure comes back typed by kind (`TranscriptionErrorKind`), and `meeting::hosted`
//!    (desktop) turns it into the app's own error, which `application::retry` schedules by.
//!
//! "Hosted" is the adapter's `HOSTED` constant, so the compiler, not a URL or a name, decides.

use std::time::Duration;

use speech_client::{BatchSttAdapter, BatchUploadLimit};

use super::super::upload::audio_channels;

/// The header the Worker reads the piece's name from.
pub(super) const NAME_HEADER: &str = "x-takeaway-chunk";
/// The header that asks for a new transcript of audio already transcribed: new, billed work.
pub(super) const RETRANSCRIBE_HEADER: &str = "x-takeaway-retranscribe";

tokio::task_local! {
    /// Set around a transcription the person asked for again (Retranscribe). Without it, the
    /// hosted API answers a piece it already transcribed with that transcript, never new work.
    pub static RETRANSCRIBE: bool;
}

tokio::task_local! {
    /// Set around a recorded meeting's piece: its app's retry loop waits out a rate limit, so
    /// the upload hands the refusal back at once.
    pub static MEETING_PIECE: ();
}

/// Whether to sleep out a rate limit inside the upload.
pub(super) fn waits_out_rate_limit<A: BatchSttAdapter>() -> bool {
    !A::HOSTED || MEETING_PIECE.try_with(|_| ()).is_err()
}

/// Where a hosted run gets a fresh access token: speech-client's, so its status checks share it.
pub use speech_client::{FRESH_TOKEN, TokenSource};

/// A fresh token for the next hosted segment, when the app gave a way to get one.
pub(super) async fn fresh_token<A: BatchSttAdapter>() -> Option<String> {
    if !A::HOSTED {
        return None;
    }
    let source = FRESH_TOKEN.try_with(Clone::clone).ok()?;
    // Only a token: anything else leaves the segment its current one, whose own 401 decides.
    match source(None).await {
        speech_client::Renewal::Token(token) => Some(token),
        _ => None,
    }
}

/// Whether this run is the person's Retranscribe.
pub(super) fn retranscribing() -> bool {
    RETRANSCRIBE.try_with(|flag| *flag).unwrap_or(false)
}

/// The transcripts of a hosted recording's segments that already came back, kept beside it until
/// the whole recording is done, so a retry never sends a delivered segment again (the hosted API
/// would refuse it once its own copy is dropped). Deleted once every segment is in. The folder is
/// tagged with the kind of run that started it: a Retranscribe keeps only what an unfinished
/// Retranscribe kept (those segments are already billed as new work), and drops a plain run's
/// copies; a plain retry reuses whatever is there.
pub(super) struct Kept {
    dir: std::path::PathBuf,
    run: &'static str,
}

impl Kept {
    pub(super) fn for_recording<A: BatchSttAdapter>(source: &str) -> Option<Self> {
        if !A::HOSTED {
            return None;
        }
        let kept = Self {
            dir: format!("{source}.kept").into(),
            run: if retranscribing() {
                "retranscribe"
            } else {
                "plain"
            },
        };
        let started_by = std::fs::read_to_string(kept.dir.join("run")).ok();
        if kept.run == "retranscribe" && started_by.as_deref() != Some("retranscribe") {
            let _ = std::fs::remove_dir_all(&kept.dir);
        }
        Some(kept)
    }

    pub(super) fn get(&self, name: &str) -> Option<speech_interface::batch::Response> {
        let bytes = std::fs::read(self.dir.join(format!("{name}.json"))).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    pub(super) fn put(&self, name: &str, response: &speech_interface::batch::Response) {
        // Best effort: a segment that isn't kept is only sent again.
        let run = self.dir.join("run");
        let _ = std::fs::create_dir_all(&self.dir).and_then(|()| {
            if !run.exists() {
                std::fs::write(&run, self.run)?;
            }
            std::fs::write(
                self.dir.join(format!("{name}.json")),
                serde_json::to_vec(response).unwrap_or_default(),
            )
        });
    }

    pub(super) fn clear(self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// What a person reads for a hosted failure, chosen by its kind before any rewording: the raw
/// words of a hosted 401 would read as an API key problem to someone who has no key. None keeps
/// the usual wording; other providers' 401s really are about their key.
pub(super) fn message<A: BatchSttAdapter>(
    kind: speech_client::TranscriptionErrorKind,
) -> Option<&'static str> {
    (A::HOSTED && kind == speech_client::TranscriptionErrorKind::SignedOut)
        .then_some("Sign in to continue.")
}

/// The segment length to re-encode a hosted piece into mono MP3, when it must be: the hosted API
/// takes only MP3 and WAV, and stereo is twice the upload for nothing, since the server answers
/// every word on one channel. Soniox bills by the second, not the byte. None for other providers.
pub(super) fn segments<A: BatchSttAdapter>(
    file_path: &str,
    limit: Option<BatchUploadLimit>,
) -> Option<Duration> {
    (A::HOSTED && reencodes(file_path)).then(|| limit.map(|limit| limit.max_duration))?
}

/// The piece's name for the hosted API, read off the blocking pool; None for other providers.
pub(super) async fn name<A: BatchSttAdapter>(session_id: &str, file_path: &str) -> Option<String> {
    if !A::HOSTED {
        return None;
    }
    let (session, path) = (session_id.to_owned(), file_path.to_owned());
    tokio::task::spawn_blocking(move || chunk_key(&session, &path))
        .await
        .ok()
        .flatten()
}

/// Whether the hosted API accepts this file as it is: it refuses anything but MP3 and WAV.
pub(super) fn takes_as_is(file_path: &str) -> bool {
    std::path::Path::new(file_path)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("mp3") || extension.eq_ignore_ascii_case("wav")
        })
}

/// Whether a piece goes to the hosted API as re-encoded mono MP3: anything but MP3 or WAV, and
/// anything with more than one channel.
pub(super) fn reencodes(file_path: &str) -> bool {
    !takes_as_is(file_path) || audio_channels(file_path).is_some_and(|channels| channels > 1)
}

/// The piece length for a hosted recording that must be cut but whose provider names no cap.
pub(super) const FALLBACK_PIECE: Duration = Duration::from_secs(3600);

/// The hosted API's fixed name for one upload, `chunk_<recording>_<digest>`, with `digest` the
/// first 32 hex (128 bits) of the upload's SHA-256. A retry of the same piece, even after a restart, gets the
/// same name, so the server holds and bills it once (Platform v0.24); a different piece, segment
/// or channel gets another. The server hashes the body too and refuses a name that doesn't match,
/// so a name billed once can never carry other audio.
pub(super) fn chunk_key(session_id: &str, file_path: &str) -> Option<String> {
    use sha2::Digest;
    use std::io::Read;
    let mut file = std::fs::File::open(file_path).ok()?;
    let mut hash = sha2::Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).ok()?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
    }
    let digest: String = hash.finalize()[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    // The server takes `chunk_`, up to 63 of `A-Za-z0-9_.:-`, then `_` and the digest.
    let recording: String = session_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || "_.:-".contains(*c))
        .take(63)
        .collect();
    Some(format!("chunk_{recording}_{digest}"))
}
