//! Where a recording lives on disk while it is made: short pieces that survive a crash, the whole
//! recording beside them, and the recovery of both.

#[cfg(target_vendor = "apple")]
mod aac;
mod chunks;
#[cfg(feature = "mp3")]
mod disk;
mod format;
#[cfg(feature = "mp3")]
mod speech;

pub use chunks::{
    ChunkedSink, DELETE_ON_STOP, PersistConfig, RecoveryAudioChunk, StorageHealth,
    acknowledge_recovery_chunk, delete_capture_audio, delete_transcribed_capture_audio,
    delete_transcribed_capture_audio_with, gap_extension, list_recovery_chunks,
    list_recovery_chunks_after, recover_interrupted_captures, recover_interrupted_captures_except,
    recover_interrupted_captures_protected, session_dir_name, was_cut_off, write_gap_audio,
};
pub use format::{Format, content_type};
#[cfg(feature = "mp3")]
pub use speech::{Speech, SpeechMap, trim_silence};

pub const SAMPLE_RATE: u32 = 16_000;

pub type Error = Box<dyn std::error::Error + Send + Sync>;
