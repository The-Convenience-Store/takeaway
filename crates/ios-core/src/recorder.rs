//! One microphone recording and what to do when the system takes the microphone away. The app only
//! reports what happened and does what it is told, so all of this runs on the Mac with no phone.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use takeaway_recording_store::{
    ChunkedSink, Error, Format, PersistConfig, SAMPLE_RATE, StorageHealth,
    list_recovery_chunks_after, recover_interrupted_captures_except,
};
use takeaway_resampler::{Async, FixedAsync, PolynomialDegree, RubatoChunkResampler};

const BLOCK: usize = 1024;

/// Keep the numbers in step with `TakeawayMicEvent` in the header.
#[derive(Clone, Copy)]
pub enum Event {
    /// A call or another app took the microphone, or it could not be started.
    Interrupted = 0,
    Resumable = 1,
    /// A headset came or went, or the media services restarted: the old engine is dead.
    Rebuilt = 2,
    /// The system does not always say when a call ends, so coming back to the app also resumes.
    AppActive = 3,
    /// Saving fell behind and buffers were thrown away.
    Missed = 4,
    /// The person pressed Pause: only their Resume starts the microphone again.
    Paused = 5,
    Unpaused = 6,
}

impl Event {
    pub fn from_code(code: i32) -> Option<Self> {
        [
            Self::Interrupted,
            Self::Resumable,
            Self::Rebuilt,
            Self::AppActive,
            Self::Missed,
            Self::Paused,
            Self::Unpaused,
        ]
        .into_iter()
        .find(|event| *event as i32 == code)
    }
}

/// Keep the numbers in step with `TakeawayMicAction` in the header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Nothing = 0,
    Stop = 1,
    /// Start a new engine, replacing any old one.
    Start = 2,
}

/// Counts through sleep, and setting the phone's time does not move it.
#[cfg(target_vendor = "apple")]
pub fn clock_ms() -> u64 {
    // From Apple's <time.h>; Rust's own `Instant` stops while the phone sleeps.
    const CLOCK_MONOTONIC_RAW: u32 = 4;
    unsafe extern "C" {
        safe fn clock_gettime_nsec_np(clock: u32) -> u64;
    }
    clock_gettime_nsec_np(CLOCK_MONOTONIC_RAW) / 1_000_000
}

/// Counts through sleep, and setting the phone's time does not move it.
#[cfg(any(target_os = "android", target_os = "linux"))]
pub fn clock_ms() -> u64 {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // `CLOCK_MONOTONIC`, and with it `Instant`, stops while the phone sleeps. This one can't fail
    // with a valid pointer.
    unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut now) };
    now.tv_sec as u64 * 1_000 + now.tv_nsec as u64 / 1_000_000
}

#[cfg(feature = "mp3")]
const FORMAT: Format = Format::Mp3Mono;
#[cfg(not(feature = "mp3"))]
const FORMAT: Format = Format::Aac;

/// An unbroken stretch of sound at one sample rate.
struct Stretch {
    sink: ChunkedSink,
    resampler: Option<RubatoChunkResampler<Async<f32>, 1>>,
    rate: u32,
    start_ms: u64,
    samples: u64,
}

impl Stretch {
    fn write(&mut self, samples: &[f32]) -> Result<(), Error> {
        let Some(resampler) = &mut self.resampler else {
            return self.save(samples);
        };
        for sample in samples {
            resampler.push_sample(*sample);
        }
        resampler.process_all_ready_blocks()?;
        match resampler.take_all_output() {
            Some(samples) => self.save(&samples),
            None => Ok(()),
        }
    }

    fn save(&mut self, samples: &[f32]) -> Result<(), Error> {
        self.samples += samples.len() as u64;
        self.sink.write(samples, &[])
    }

    /// Where it ended, and whether everything reached the disk.
    fn finish(mut self) -> (u64, Result<(), Error>) {
        let tail = self.write_tail();
        let end_ms = self.start_ms + self.samples * 1000 / u64::from(SAMPLE_RATE);
        (end_ms, self.sink.finish().and(tail))
    }

    fn write_tail(&mut self) -> Result<(), Error> {
        let Some(resampler) = &mut self.resampler else {
            return Ok(());
        };
        resampler.process_partial_block(true)?;
        match resampler.take_all_output() {
            Some(samples) => self.save(&samples),
            None => Ok(()),
        }
    }
}

pub struct Recording {
    pub note_id: String,
    dir: PathBuf,
    started_at: u64,
    started_clock: u64,
    end_ms: u64,
    stretch: Option<Stretch>,
    interrupted: bool,
    paused: bool,
    missed: bool,
    failure: Option<String>,
    storage_problem: Arc<Mutex<Option<String>>>,
}

impl Recording {
    /// `started_at` is the time of day; `clock`, here and below, is [`clock_ms`].
    pub fn new(sessions: &Path, note_id: String, started_at: u64, clock: u64) -> Self {
        Self {
            dir: sessions.join(&note_id),
            note_id,
            started_at,
            started_clock: clock,
            end_ms: 0,
            stretch: None,
            interrupted: false,
            paused: false,
            missed: false,
            failure: None,
            storage_problem: Arc::default(),
        }
    }

    /// `clock` is when the last of `samples` was heard.
    pub fn write(&mut self, samples: &[f32], rate: u32, clock: u64) -> Result<(), String> {
        if let Some(failure) = &self.failure {
            return Err(failure.clone());
        }
        // The old engine can still hand over a buffer while it is being stopped.
        if self.interrupted || samples.is_empty() || rate == 0 {
            return Ok(());
        }
        let written = self.try_write(samples, rate, clock);
        if let Err(error) = written {
            self.close();
            self.failure.get_or_insert(error.to_string());
        }
        self.failure.clone().map_or(Ok(()), Err)
    }

    fn try_write(&mut self, samples: &[f32], rate: u32, clock: u64) -> Result<(), Error> {
        if self.stretch.as_ref().is_some_and(|open| open.rate != rate) {
            self.close();
        }
        if self.stretch.is_none() {
            let length_ms = samples.len() as u64 * 1000 / u64::from(rate);
            let start_ms = clock.saturating_sub(self.started_clock + length_ms);
            self.stretch = Some(self.open(rate, start_ms.max(self.end_ms))?);
        }
        match &mut self.stretch {
            Some(stretch) => stretch.write(samples),
            None => Ok(()),
        }
    }

    fn open(&self, rate: u32, start_ms: u64) -> Result<Stretch, Error> {
        let resampler = if rate == SAMPLE_RATE {
            None
        } else {
            let resampler = Async::new_poly(
                f64::from(SAMPLE_RATE) / f64::from(rate),
                1.0,
                PolynomialDegree::Cubic,
                BLOCK,
                1,
                FixedAsync::Input,
            )?;
            Some(RubatoChunkResampler::new(resampler, BLOCK, BLOCK))
        };
        let problem = Arc::clone(&self.storage_problem);
        let on_health = move |health| {
            *problem.lock().unwrap_or_else(PoisonError::into_inner) = match health {
                StorageHealth::Delayed(reason) => Some(reason),
                StorageHealth::DiskLow => Some("Storage is almost full".into()),
                StorageHealth::Resumed | StorageHealth::DiskOk => None,
            };
        };
        Ok(Stretch {
            sink: ChunkedSink::new(
                &self.dir,
                self.started_at,
                start_ms,
                true,
                false,
                PersistConfig::new(FORMAT, Arc::new(on_health)),
            )?,
            resampler,
            rate,
            start_ms,
            samples: 0,
        })
    }

    fn close(&mut self) {
        if let Some(stretch) = self.stretch.take() {
            let (end_ms, saved) = stretch.finish();
            self.end_ms = end_ms;
            if let Err(error) = saved {
                self.failure.get_or_insert(error.to_string());
            }
        }
    }

    pub fn on_event(&mut self, event: Event) -> Action {
        match event {
            Event::Paused => self.paused = true,
            Event::Unpaused => self.paused = false,
            _ => {}
        }
        match event {
            Event::Interrupted | Event::Paused => {
                self.close();
                self.interrupted = true;
                Action::Stop
            }
            _ if self.failure.is_some() => Action::Stop,
            _ if self.paused => Action::Nothing,
            Event::Rebuilt => {
                self.close();
                self.interrupted = false;
                Action::Start
            }
            Event::Missed => {
                // What follows starts a new piece, so it keeps its own time.
                self.close();
                self.missed = true;
                Action::Nothing
            }
            Event::Resumable | Event::AppActive | Event::Unpaused if self.interrupted => {
                self.interrupted = false;
                Action::Start
            }
            Event::Resumable | Event::AppActive | Event::Unpaused => Action::Nothing,
        }
    }

    pub fn is_interrupted(&self) -> bool {
        self.interrupted
    }

    pub fn started_at(&self) -> u64 {
        self.started_at
    }

    pub fn problem(&self) -> Option<String> {
        let storage = || {
            self.storage_problem
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        };
        let missed = || self.missed.then(|| "Some sound was not saved".into());
        self.failure.clone().or_else(storage).or_else(missed)
    }

    pub fn finish(mut self) -> Result<(), String> {
        self.close();
        self.failure.map_or(Ok(()), Err)
    }
}

/// Saves what a crash or a forced quit left half written. Nothing may be recording.
pub fn recover(sessions: &Path) {
    mark_cut_off(sessions);
    let none = HashSet::new();
    // A damaged folder must not hide the other recordings, so it is only logged.
    if let Err(error) =
        recover_interrupted_captures_except(sessions, &none, &none, &mut |_, _, _| {})
    {
        tracing::warn!(?error, "recording_recovery_incomplete");
    }
}

/// Left in a note's folder when one of its recordings stopped early. It outlives the sound.
const CUT_OFF: &str = "cut-off";

/// Whether a recording in this note's folder stopped early.
pub fn cut_off(folder: &Path) -> bool {
    folder.join(CUT_OFF).is_file()
}

/// A half-written piece is what a forced quit leaves. Best effort: recovery goes on without the mark.
fn mark_cut_off(sessions: &Path) {
    for folder in std::fs::read_dir(sessions).into_iter().flatten().flatten() {
        let folder = folder.path();
        let half_written = std::fs::read_dir(folder.join("audio-recovery"))
            .into_iter()
            .flatten()
            .flatten()
            .any(|entry| entry.path().extension().is_some_and(|end| end == "part"));
        if half_written && let Err(error) = std::fs::File::create(folder.join(CUT_OFF)) {
            tracing::warn!(?error, "cut_off_not_marked");
        }
    }
}

/// A recording whose sound still waits to be transcribed.
pub struct Waiting {
    pub note_id: String,
    pub started_at: u64,
    pub saved_ms: u64,
    /// It stopped early: recovery had to save a half-written piece.
    pub cut_off: bool,
}

pub fn waiting(sessions: &Path) -> std::io::Result<Vec<Waiting>> {
    let mut waiting = Vec::new();
    if !sessions.try_exists()? {
        return Ok(waiting);
    }
    for entry in std::fs::read_dir(sessions)? {
        let entry = entry?;
        let (mut after, mut started_at, mut saved_ms) = (None, None, 0);
        loop {
            let page = list_recovery_chunks_after(&entry.path(), after)?;
            let Some(last) = page.last() else { break };
            after = Some((last.capture_started_at, last.start_ms));
            started_at.get_or_insert(page[0].capture_started_at);
            saved_ms += page
                .iter()
                .map(|piece| piece.end_ms - piece.start_ms)
                .sum::<u64>();
        }
        if let Some(started_at) = started_at {
            waiting.push(Waiting {
                note_id: entry.file_name().to_string_lossy().into_owned(),
                started_at,
                saved_ms,
                cut_off: cut_off(&entry.path()),
            });
        }
    }
    waiting.sort_unstable_by_key(|recording| std::cmp::Reverse(recording.started_at));
    Ok(waiting)
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: u64 = 1_800_000_000_000;
    /// The phone's clock when recording starts: it has nothing to do with the time of day.
    const C0: u64 = 7_000;

    /// A microphone that plays a tone in 100 ms buffers and moves the clock along with it.
    struct FakeMicrophone {
        now: u64,
        rate: u32,
    }

    impl FakeMicrophone {
        fn speak(&mut self, recording: &mut Recording, seconds: u64) {
            let tone: Vec<f32> = (0..self.rate / 10)
                .map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / self.rate as f32).sin() * 0.3)
                .collect();
            for _ in 0..seconds * 10 {
                self.now += 100;
                recording.write(&tone, self.rate, self.now).unwrap();
            }
        }
    }

    fn pieces(sessions: &Path) -> Vec<(u64, u64)> {
        list_recovery_chunks_after(&sessions.join("note"), None)
            .unwrap()
            .iter()
            .map(|piece| (piece.start_ms, piece.end_ms))
            .collect()
    }

    fn assert_near(pieces: &[(u64, u64)], expected: &[(u64, u64)]) {
        assert_eq!(pieces.len(), expected.len(), "{pieces:?}");
        for (piece, expected) in pieces.iter().zip(expected) {
            // The resampler pads its last block of 1024 samples.
            assert!(
                piece.0.abs_diff(expected.0) <= 50 && piece.1.abs_diff(expected.1) <= 50,
                "{pieces:?}"
            );
        }
    }

    #[test]
    fn a_call_and_a_headset_change_keep_every_piece_at_its_own_time() {
        let sessions = tempfile::tempdir().unwrap();
        let mut recording = Recording::new(sessions.path(), "note".into(), T0, C0);
        let mut mic = FakeMicrophone {
            now: C0,
            rate: 48_000,
        };
        mic.speak(&mut recording, 3);

        assert_eq!(recording.on_event(Event::Interrupted), Action::Stop);
        // Safe on disk before the call is over, and a late buffer adds nothing.
        assert_near(&pieces(sessions.path()), &[(0, 3_000)]);
        recording.write(&[0.1; 4_800], 48_000, mic.now).unwrap();
        mic.now += 60_000;
        assert_eq!(recording.on_event(Event::Resumable), Action::Start);
        assert_eq!(recording.on_event(Event::AppActive), Action::Nothing);
        mic.speak(&mut recording, 2);

        assert_eq!(recording.on_event(Event::Rebuilt), Action::Start);
        mic.now += 500;
        mic.rate = 16_000;
        mic.speak(&mut recording, 2);
        recording.finish().unwrap();

        assert_near(
            &pieces(sessions.path()),
            &[(0, 3_000), (63_000, 65_000), (65_500, 67_500)],
        );
    }

    #[test]
    fn a_microphone_that_cannot_start_waits_for_the_app_to_come_back() {
        let sessions = tempfile::tempdir().unwrap();
        let mut recording = Recording::new(sessions.path(), "note".into(), T0, C0);
        assert_eq!(recording.on_event(Event::Rebuilt), Action::Start);
        assert_eq!(recording.on_event(Event::Interrupted), Action::Stop);
        assert!(recording.is_interrupted());
        assert_eq!(recording.on_event(Event::AppActive), Action::Start);
        assert!(!recording.is_interrupted());
    }

    #[test]
    fn only_the_person_ends_their_own_pause() {
        let sessions = tempfile::tempdir().unwrap();
        let mut recording = Recording::new(sessions.path(), "note".into(), T0, C0);
        // The microphone could not start, so a retry is on its way when they press Pause.
        assert_eq!(recording.on_event(Event::Interrupted), Action::Stop);
        assert_eq!(recording.on_event(Event::Paused), Action::Stop);
        for event in [Event::Resumable, Event::Rebuilt, Event::AppActive] {
            assert_eq!(recording.on_event(event), Action::Nothing);
        }
        // A call that comes and goes during the pause does not end it either.
        assert_eq!(recording.on_event(Event::Interrupted), Action::Stop);
        assert_eq!(recording.on_event(Event::Resumable), Action::Nothing);
        assert!(recording.is_interrupted());
        assert_eq!(recording.on_event(Event::Unpaused), Action::Start);
        assert!(!recording.is_interrupted());
    }

    #[test]
    fn a_clock_that_goes_back_never_overwrites_an_earlier_piece() {
        let sessions = tempfile::tempdir().unwrap();
        let mut recording = Recording::new(sessions.path(), "note".into(), T0, C0);
        let mut mic = FakeMicrophone {
            now: C0,
            rate: 16_000,
        };
        mic.speak(&mut recording, 2);
        recording.on_event(Event::Rebuilt);
        mic.now = 0;
        mic.speak(&mut recording, 1);
        recording.finish().unwrap();
        assert_eq!(pieces(sessions.path()), [(0, 2_000), (2_000, 3_000)]);
    }

    #[test]
    fn missed_buffers_are_reported_and_later_sound_keeps_its_time() {
        let sessions = tempfile::tempdir().unwrap();
        let mut recording = Recording::new(sessions.path(), "note".into(), T0, C0);
        let mut mic = FakeMicrophone {
            now: C0,
            rate: 16_000,
        };
        mic.speak(&mut recording, 2);
        assert_eq!(recording.on_event(Event::Missed), Action::Nothing);
        mic.now += 5_000;
        mic.speak(&mut recording, 1);
        assert!(recording.problem().is_some());
        recording.finish().unwrap();
        assert_eq!(pieces(sessions.path()), [(0, 2_000), (7_000, 8_000)]);
    }

    #[test]
    fn audio_that_cannot_be_saved_stops_the_microphone_and_says_so() {
        let sessions = tempfile::tempdir().unwrap();
        std::fs::write(sessions.path().join("note"), "in the way").unwrap();
        let mut recording = Recording::new(sessions.path(), "note".into(), T0, C0);
        assert!(recording.write(&[0.1; 1_600], 16_000, C0 + 100).is_err());
        assert!(recording.problem().is_some());
        assert_eq!(recording.on_event(Event::Rebuilt), Action::Stop);
        assert!(recording.finish().is_err());
    }
}
