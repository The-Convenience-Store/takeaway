//! How much of a recording is transcribed, counted from the pieces still waiting on disk.

use std::path::Path;

use takeaway_listener_core::actors::recorder::{RecoveryAudioChunk, list_recovery_chunks_after};

/// Recordings shorter than this get no count: it would be over before it is read.
const COUNT_FROM_MS: u64 = 120_000;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Written {
    done_ms: u64,
    total_ms: u64,
}

impl Written {
    /// `None` when no piece waits. Pieces are released as they are transcribed and the last
    /// one ends the recording, so its end is the length and what is gone is written.
    fn of(chunks: impl IntoIterator<Item = RecoveryAudioChunk>) -> Option<Self> {
        let (total_ms, left_ms) = chunks.into_iter().fold((0, 0), |(total, left), chunk| {
            (
                chunk.end_ms.max(total),
                left + chunk.end_ms.saturating_sub(chunk.start_ms),
            )
        });
        (total_ms > 0).then(|| Self {
            done_ms: total_ms.saturating_sub(left_ms),
            total_ms,
        })
    }

    /// Reads the note's folder.
    pub fn read(directory: &Path) -> Option<Self> {
        let mut chunks = Vec::new();
        let mut after = None;
        loop {
            let page = list_recovery_chunks_after(directory, after).ok()?;
            let Some(last) = page.last() else {
                return Self::of(chunks);
            };
            after = Some((last.capture_started_at, last.start_ms));
            chunks.extend(page);
        }
    }

    /// Never goes back: a later piece transcribed first would otherwise shorten the recording.
    pub fn after(self, before: Option<Self>) -> Self {
        before.map_or(self, |before| Self {
            done_ms: self.done_ms.max(before.done_ms),
            total_ms: self.total_ms.max(before.total_ms),
        })
    }

    /// Whole minutes written and in all, for a recording long enough to count.
    pub fn minutes(self) -> Option<(u64, u64)> {
        (self.total_ms >= COUNT_FROM_MS).then_some((self.done_ms / 60_000, self.total_ms / 60_000))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(pieces: &[(u64, u64)]) -> tempfile::TempDir {
        let directory = tempfile::tempdir().unwrap();
        let waiting = directory.path().join("audio-recovery");
        std::fs::create_dir(&waiting).unwrap();
        for (start, end) in pieces {
            std::fs::write(waiting.join(format!("1-{start}-{end}-{start}.mp3")), b"x").unwrap();
        }
        directory
    }

    fn minute(number: u64) -> (u64, u64) {
        (number * 60_000, (number + 1) * 60_000)
    }

    #[test]
    fn the_count_is_what_is_gone_from_the_folder() {
        let waiting: Vec<_> = (62..86).map(minute).collect();
        let written = Written::read(folder(&waiting).path()).unwrap();
        assert_eq!(written.minutes(), Some((62, 86)));
        // Longer than one page of pieces.
        let waiting: Vec<_> = (0..300).map(minute).collect();
        let written = Written::read(folder(&waiting).path()).unwrap();
        assert_eq!(written.minutes(), Some((0, 300)));
    }

    #[test]
    fn nothing_waiting_or_a_short_recording_has_no_count() {
        assert_eq!(Written::read(folder(&[]).path()), None);
        let written = Written::read(folder(&[(0, 60_000), (60_000, 90_000)]).path()).unwrap();
        assert_eq!(written.minutes(), None);
    }

    #[test]
    fn the_count_only_moves_forward() {
        let before = Written::read(folder(&[minute(5), minute(9)]).path()).unwrap();
        // The last piece went first: the folder alone now says a shorter recording.
        let now = Written::read(folder(&[minute(5)]).path()).unwrap();
        assert_eq!(now.after(Some(before)).minutes(), Some((8, 10)));
    }
}
