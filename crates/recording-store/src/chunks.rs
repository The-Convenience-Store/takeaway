use std::borrow::Cow;
use std::collections::{HashSet, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use takeaway_audio_utils::Source;

use crate::format::{Encoder, extension_of};
use crate::{Error, Format, SAMPLE_RATE};

const CHUNK_SAMPLES: u64 = SAMPLE_RATE as u64 * 60;
const DISK_RESERVE_BYTES: u64 = 256 * 1024 * 1024;
const RECOVERY_BUDGET_BYTES: u64 = 256 * 1024 * 1024;
const AUDIO_BUFFER_LIMIT_BYTES: usize = 64 * 1024 * 1024;
const STORAGE_CHECK_INTERVAL: Duration = Duration::from_secs(5);
const WRITE_INTERVAL: Duration = Duration::from_secs(1);
const RETRY_INTERVAL: Duration = Duration::from_secs(5);
const FINISH_DEADLINE: Duration = Duration::from_secs(10);
const BUFFER_FULL_ERROR: &str = "Audio buffer is full while storage is unavailable";
const DISK_FULL_ERROR: &str = "Disk is full: audio saving stopped";
const UNSAVED_AUDIO_ERROR: &str = "Buffered audio could not be saved before recording stopped";
const PERSISTENCE_STOPPED_ERROR: &str = "Audio persistence stopped unexpectedly";
const RECOVERY_FULL_ERROR: &str =
    "Audio recovery storage is full; unresolved audio has been preserved";
const RECOVERY_DIR: &str = "audio-recovery";
const PIECE_EXTENSIONS: [&str; 3] = [".mp3", ".aac", ".gap"];
pub const DELETE_ON_STOP: &str = ".delete-audio-on-stop";

/// A published chunk, or a `.gap` standing for audio only the main recording holds (see
/// [`write_gap_audio`]).
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RecoveryAudioChunk {
    pub id: String,
    pub path: String,
    pub capture_started_at: u64,
    pub start_ms: u64,
    pub audio_start_ms: u64,
    pub end_ms: u64,
}

pub enum StorageHealth {
    Delayed(String),
    Resumed,
    DiskLow,
    DiskOk,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiskSpace {
    Ample,
    Low,
}

pub struct PersistConfig {
    pub format: Format,
    pub check: fn(&Path) -> std::io::Result<DiskSpace>,
    pub sync: fn(&File) -> std::io::Result<()>,
    pub retry_interval: Duration,
    pub finish_deadline: Duration,
    pub buffer_limit_bytes: usize,
    pub on_health: Arc<dyn Fn(StorageHealth) + Send + Sync>,
}

impl PersistConfig {
    pub fn new(format: Format, on_health: Arc<dyn Fn(StorageHealth) + Send + Sync>) -> Self {
        Self {
            format,
            check: check_storage,
            sync: File::sync_all,
            retry_interval: RETRY_INTERVAL,
            finish_deadline: FINISH_DEADLINE,
            buffer_limit_bytes: AUDIO_BUFFER_LIMIT_BYTES,
            on_health,
        }
    }
}

#[derive(Clone, Copy)]
enum Target {
    Chunk,
    Archive,
}

enum PersistOp {
    OpenChunk {
        partial: PathBuf,
    },
    Append {
        target: Target,
        bytes: Vec<u8>,
    },
    CloseChunk {
        ready: PathBuf,
    },
    Finish,
    #[cfg(test)]
    Barrier(Sender<()>),
}

/// One audio file plus the bytes that are not durable yet. `unsynced` holds
/// everything received since the last successful sync, `written` how much of it
/// reached the file descriptor, and `dirty` that the file content cannot be
/// trusted and has to be rewritten from memory before the next sync.
struct TargetState {
    path: PathBuf,
    append: bool,
    file: Option<File>,
    synced_len: u64,
    unsynced: Vec<u8>,
    written: usize,
    dirty: bool,
}

impl TargetState {
    fn new(path: PathBuf, append: bool) -> Self {
        Self {
            path,
            append,
            file: None,
            synced_len: 0,
            unsynced: Vec::new(),
            written: 0,
            dirty: false,
        }
    }

    fn open(&mut self) -> std::io::Result<&mut File> {
        if self.file.is_none() {
            // Not append mode: Windows then refuses `set_len`, which a retry needs.
            let mut file = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(!self.append)
                .open(&self.path)?;
            if self.append {
                self.synced_len = file.seek(SeekFrom::End(0))?;
            }
            self.file = Some(file);
        }
        Ok(self.file.as_mut().expect("file is open"))
    }

    fn clean(&self) -> bool {
        !self.dirty && self.written == self.unsynced.len()
    }

    fn write_pending(&mut self) -> std::io::Result<()> {
        if self.clean() {
            return Ok(());
        }
        let result = self.write_now();
        if result.is_err() {
            self.dirty = true;
        }
        result
    }

    fn write_now(&mut self) -> std::io::Result<()> {
        self.open()?;
        let Self {
            file,
            synced_len,
            unsynced,
            written,
            dirty,
            ..
        } = self;
        let file = file.as_mut().expect("file is open");
        if *dirty {
            file.set_len(*synced_len)?;
            file.seek(SeekFrom::Start(*synced_len))?;
            file.write_all(unsynced)?;
        } else {
            file.write_all(&unsynced[*written..])?;
        }
        *written = unsynced.len();
        *dirty = false;
        Ok(())
    }

    fn sync(&mut self, sync: fn(&File) -> std::io::Result<()>) -> std::io::Result<()> {
        let result = self.open().and_then(|file| sync(file));
        if result.is_err() {
            self.dirty = true;
        }
        result
    }

    fn drop_synced(&mut self, buffered: &AtomicUsize) {
        let len = self.unsynced.len();
        self.synced_len += len as u64;
        self.unsynced.clear();
        self.written = 0;
        buffered.fetch_sub(len, Ordering::Relaxed);
    }
}

struct PendingChunk {
    state: TargetState,
    ready: Option<PathBuf>,
    /// The bytes of the main recording this chunk covers, from when it opened to when it closed.
    archive: (u64, u64),
    /// Its audio was let go while the recovery folder was full, so it publishes as a gap that
    /// recovery fills from the main recording.
    dropped: bool,
}

/// Owns every audio file. Keeps encoded bytes in memory while storage is
/// unhealthy and writes them in order once it recovers, so a slow or full disk
/// delays saving instead of losing audio.
struct Persister {
    session_dir: PathBuf,
    config: PersistConfig,
    buffered: Arc<AtomicUsize>,
    aborted: Arc<OnceLock<String>>,
    archive: Option<TargetState>,
    chunks: VecDeque<PendingChunk>,
    healthy: bool,
    disk_space: DiskSpace,
    recovery_full: bool,
    finishing: bool,
    last_check: Option<Instant>,
    last_write: Instant,
    last_retry: Instant,
}

impl Persister {
    fn new(
        session_dir: PathBuf,
        retain_audio: bool,
        config: PersistConfig,
        buffered: Arc<AtomicUsize>,
        aborted: Arc<OnceLock<String>>,
    ) -> Self {
        let archive = retain_audio.then(|| {
            TargetState::new(
                session_dir.join(format!("audio.{}", config.format.extension())),
                true,
            )
        });
        Self {
            session_dir,
            config,
            buffered,
            aborted,
            archive,
            chunks: VecDeque::new(),
            healthy: true,
            disk_space: DiskSpace::Ample,
            recovery_full: false,
            finishing: false,
            last_check: None,
            last_write: Instant::now() - WRITE_INTERVAL,
            last_retry: Instant::now(),
        }
    }

    fn run(mut self, ops: Receiver<PersistOp>) -> Result<(), String> {
        loop {
            if let Some(error) = self.abort_message().map(str::to_owned) {
                match ops.recv_timeout(self.config.retry_interval) {
                    Ok(PersistOp::Append { bytes, .. }) => {
                        self.buffered.fetch_sub(bytes.len(), Ordering::Relaxed);
                    }
                    #[cfg(test)]
                    Ok(PersistOp::Barrier(reply)) => {
                        let _ = reply.send(());
                    }
                    Ok(PersistOp::Finish) | Err(RecvTimeoutError::Disconnected) => {
                        return Err(error);
                    }
                    Ok(PersistOp::OpenChunk { .. } | PersistOp::CloseChunk { .. })
                    | Err(RecvTimeoutError::Timeout) => {}
                }
                continue;
            }
            let timeout = if self.healthy {
                WRITE_INTERVAL
            } else {
                self.config.retry_interval
            };
            match ops.recv_timeout(timeout) {
                Ok(PersistOp::OpenChunk { partial }) => {
                    let start = self.archive_len();
                    self.chunks.push_back(PendingChunk {
                        state: TargetState::new(partial, false),
                        ready: None,
                        archive: (start, start),
                        dropped: self.recovery_full && self.archive.is_some(),
                    });
                    self.pump(false);
                }
                Ok(PersistOp::Append { target, bytes }) => {
                    self.append(target, bytes);
                    self.pump(false);
                }
                Ok(PersistOp::CloseChunk { ready }) => {
                    let end = self.archive_len();
                    if let Some(chunk) = self
                        .chunks
                        .iter_mut()
                        .rev()
                        .find(|chunk| chunk.ready.is_none())
                    {
                        chunk.ready = Some(ready);
                        chunk.archive.1 = end;
                    }
                    self.pump(true);
                }
                #[cfg(test)]
                Ok(PersistOp::Barrier(reply)) => loop {
                    if self.abort_message().is_some() {
                        let _ = reply.send(());
                        break;
                    }
                    if self.pump(true) {
                        match self.sync_barrier() {
                            Ok(()) => {
                                let _ = reply.send(());
                                break;
                            }
                            Err(error) => self.handle_error(&error),
                        }
                    }
                    std::thread::sleep(self.config.retry_interval);
                },
                Ok(PersistOp::Finish) | Err(RecvTimeoutError::Disconnected) => {
                    return self.finish();
                }
                Err(RecvTimeoutError::Timeout) => {
                    self.pump(false);
                }
            }
        }
    }

    fn append(&mut self, target: Target, bytes: Vec<u8>) {
        let state = match target {
            Target::Chunk => self
                .chunks
                .back_mut()
                .filter(|chunk| !chunk.dropped)
                .map(|chunk| &mut chunk.state),
            Target::Archive => self.archive.as_mut(),
        };
        let Some(state) = state else {
            self.buffered.fetch_sub(bytes.len(), Ordering::Relaxed);
            return;
        };
        state.unsynced.extend_from_slice(&bytes);
    }

    /// Writes and publishes what it can, and returns whether everything
    /// received so far is on disk.
    fn pump(&mut self, force: bool) -> bool {
        if self.abort_message().is_some() {
            return false;
        }
        if !self.healthy {
            if !force && self.last_retry.elapsed() < self.config.retry_interval {
                return false;
            }
            self.last_retry = Instant::now();
        } else if !force && self.last_write.elapsed() < WRITE_INTERVAL && !self.has_ready_chunk() {
            return self.persisted();
        }
        match self.attempt() {
            Ok(()) => {
                self.last_write = Instant::now();
                if !self.healthy {
                    self.healthy = true;
                    (self.config.on_health)(StorageHealth::Resumed);
                }
                self.persisted()
            }
            Err(error) => {
                self.handle_error(&error);
                false
            }
        }
    }

    fn abort_message(&self) -> Option<&str> {
        self.aborted.get().map(String::as_str)
    }

    fn handle_error(&mut self, error: &std::io::Error) {
        if matches!(
            error.kind(),
            std::io::ErrorKind::StorageFull | std::io::ErrorKind::QuotaExceeded
        ) {
            self.aborted.get_or_init(|| DISK_FULL_ERROR.to_owned());
            let mut released = self
                .chunks
                .iter()
                .map(|chunk| chunk.state.unsynced.len())
                .sum::<usize>();
            self.chunks.clear();
            if let Some(archive) = self.archive.take() {
                released += archive.unsynced.len();
            }
            if released > 0 {
                self.buffered.fetch_sub(released, Ordering::Relaxed);
            }
            self.healthy = false;
        } else {
            self.mark_unhealthy(error);
        }
    }

    fn mark_unhealthy(&mut self, error: &std::io::Error) {
        if self.healthy {
            self.healthy = false;
            (self.config.on_health)(StorageHealth::Delayed(error.to_string()));
        }
        self.last_retry = Instant::now();
    }

    #[cfg(test)]
    fn sync_barrier(&mut self) -> std::io::Result<()> {
        self.sync_archive()?;
        let sync = self.config.sync;
        for chunk in self.chunks.iter_mut().filter(|chunk| !chunk.dropped) {
            chunk.state.write_pending()?;
            chunk.state.sync(sync)?;
        }
        Ok(())
    }

    fn attempt(&mut self) -> std::io::Result<()> {
        match self.check() {
            Ok(_) => {}
            // The main recording holds every second, so chunk audio is let go instead of piling
            // up in memory; each chunk becomes a gap recovery fills from the main recording.
            Err(error) if is_recovery_full(&error) && self.archive.is_some() => {
                self.drop_chunk_audio()?;
            }
            // Without a main recording ("Don't save") the chunks are the only copy, so they keep
            // saving past the budget; the disk reserve still guards the disk.
            Err(error) if is_recovery_full(&error) => {}
            Err(error) => {
                if let Some(archive) = &mut self.archive
                    && !archive.unsynced.is_empty()
                {
                    archive.dirty = true;
                }
                for chunk in &mut self.chunks {
                    if !chunk.state.unsynced.is_empty() {
                        chunk.state.dirty = true;
                    }
                }
                return Err(error);
            }
        }
        if let Some(archive) = &mut self.archive {
            archive.write_pending()?;
        }
        for chunk in &mut self.chunks {
            chunk.state.write_pending()?;
        }
        while self
            .chunks
            .front()
            .is_some_and(|chunk| chunk.ready.is_some())
        {
            self.publish_front()?;
        }
        if self.finishing && self.chunks.is_empty() {
            self.sync_archive()?;
        }
        Ok(())
    }

    fn check(&mut self) -> std::io::Result<DiskSpace> {
        if self.healthy
            && self
                .last_check
                .is_some_and(|checked| checked.elapsed() < STORAGE_CHECK_INTERVAL)
        {
            return if self.recovery_full {
                Err(std::io::Error::other(RECOVERY_FULL_ERROR))
            } else {
                Ok(self.disk_space)
            };
        }
        let checked = (self.config.check)(&self.session_dir);
        self.recovery_full = checked.as_ref().is_err_and(is_recovery_full);
        if self.recovery_full {
            self.last_check = Some(Instant::now());
        }
        let disk_space = checked?;
        self.last_check = Some(Instant::now());
        if disk_space != self.disk_space {
            let event = match disk_space {
                DiskSpace::Ample => StorageHealth::DiskOk,
                DiskSpace::Low => StorageHealth::DiskLow,
            };
            (self.config.on_health)(event);
            self.disk_space = disk_space;
        }
        Ok(disk_space)
    }

    /// The archive is durable before the chunk that covers the same audio, so a
    /// published chunk never describes audio the archive is missing.
    fn publish_front(&mut self) -> std::io::Result<()> {
        self.sync_archive()?;
        let sync = self.config.sync;
        let chunk = self.chunks.front_mut().expect("a chunk is ready");
        if chunk.dropped {
            let ready = chunk.ready.as_deref().expect("a chunk is ready");
            write_gap(ready, chunk.archive, sync)?;
            self.chunks.pop_front();
            return Ok(());
        }
        chunk.state.write_pending()?;
        chunk.state.sync(sync)?;
        let ready = chunk.ready.clone().expect("a chunk is ready");
        if let Err(error) = std::fs::rename(&chunk.state.path, &ready) {
            chunk.state.dirty = true;
            return Err(error);
        }
        self.buffered
            .fetch_sub(chunk.state.unsynced.len(), Ordering::Relaxed);
        self.chunks.pop_front();
        Ok(())
    }

    /// Where the main recording ends once everything received is written, in bytes.
    fn archive_len(&self) -> u64 {
        self.archive.as_ref().map_or(0, |archive| {
            let on_disk = if archive.file.is_some() {
                archive.synced_len
            } else {
                std::fs::metadata(&archive.path).map_or(0, |meta| meta.len())
            };
            on_disk + archive.unsynced.len() as u64
        })
    }

    fn drop_chunk_audio(&mut self) -> std::io::Result<()> {
        for chunk in self.chunks.iter_mut().filter(|chunk| !chunk.dropped) {
            chunk.state.file = None;
            match std::fs::remove_file(&chunk.state.path) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
            self.buffered
                .fetch_sub(chunk.state.unsynced.len(), Ordering::Relaxed);
            chunk.state.unsynced = Vec::new();
            chunk.state.written = 0;
            chunk.state.dirty = false;
            chunk.dropped = true;
        }
        Ok(())
    }

    fn sync_archive(&mut self) -> std::io::Result<()> {
        let sync = self.config.sync;
        let Some(archive) = &mut self.archive else {
            return Ok(());
        };
        if archive.unsynced.is_empty() {
            return Ok(());
        }
        archive.write_pending()?;
        archive.sync(sync)?;
        archive.drop_synced(&self.buffered);
        Ok(())
    }

    fn has_ready_chunk(&self) -> bool {
        self.chunks.iter().any(|chunk| chunk.ready.is_some())
    }

    fn persisted(&self) -> bool {
        self.healthy
            && !self.has_ready_chunk()
            && self.chunks.iter().all(|chunk| chunk.state.clean())
            && self.archive.as_ref().is_none_or(TargetState::clean)
    }

    fn saved(&self) -> bool {
        self.chunks.is_empty()
            && self
                .archive
                .as_ref()
                .is_none_or(|archive| archive.unsynced.is_empty())
    }

    fn finish(mut self) -> Result<(), String> {
        if let Some(error) = self.abort_message() {
            return Err(error.to_owned());
        }
        self.finishing = true;
        let deadline = Instant::now() + self.config.finish_deadline;
        loop {
            self.pump(true);
            if let Some(error) = self.abort_message() {
                return Err(error.to_owned());
            }
            if self.saved() {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(UNSAVED_AUDIO_ERROR.to_owned());
            }
            std::thread::sleep(self.config.retry_interval);
        }
    }
}

pub struct ChunkedSink {
    format: Format,
    dir: PathBuf,
    capture_started_at: u64,
    start_ms: u64,
    chunk_samples: u64,
    audio_start_ms: u64,
    history: VecDeque<(Vec<f32>, Vec<f32>)>,
    history_samples: usize,
    chunk: Option<Encoder>,
    archive: Option<Encoder>,
    ops: Option<Sender<PersistOp>>,
    persistence: Option<std::thread::JoinHandle<Result<(), String>>>,
    buffered: Arc<AtomicUsize>,
    aborted: Arc<OnceLock<String>>,
    buffer_limit_bytes: usize,
    pub recovered_audio: bool,
}

impl ChunkedSink {
    pub fn new(
        session_dir: &Path,
        capture_started_at: u64,
        offset_ms: u64,
        retain_audio: bool,
        preserve_existing_archive: bool,
        config: PersistConfig,
    ) -> Result<Self, Error> {
        std::fs::create_dir_all(session_dir)?;
        recover_partial_chunks(session_dir)?;
        let stop_marker = session_dir.join(DELETE_ON_STOP);
        if stop_marker.exists() {
            if preserve_existing_archive {
                // An earlier retained recording owns the shared archive; clear any stale stop
                // marker without unlinking the archive so startup cleanup cannot delete it.
                std::fs::remove_file(&stop_marker)?;
            } else if retain_audio {
                // Earlier zero-retention audio stays until its transcript is recovered.
                if has_pending_recovery_audio(session_dir)? {
                    std::fs::remove_file(&stop_marker)?;
                } else {
                    delete_capture_audio(session_dir)?;
                }
            }
        }
        if !retain_audio && !preserve_existing_archive {
            File::create(&stop_marker)?.sync_all()?;
        }
        #[cfg(not(feature = "mp3"))]
        let recovered_audio = false;
        #[cfg(feature = "mp3")]
        let mut recovered_audio = false;
        // Recover an interrupted WAV or Ogg recording, or carry on one from a phone.
        #[cfg(feature = "mp3")]
        if retain_audio
            && !session_dir.join("audio.mp3").exists()
            && ["audio.wav", "audio.ogg", "audio.aac"]
                .iter()
                .any(|name| session_dir.join(name).exists())
        {
            let mut sink = crate::disk::create_disk_sink(session_dir)?;
            recovered_audio = sink.recovered_audio;
            crate::disk::finalize_disk_sink(&mut sink)?;
        }
        let dir = session_dir.join(RECOVERY_DIR);
        std::fs::create_dir_all(&dir)?;
        let archive = retain_audio
            .then(|| Encoder::new(config.format))
            .transpose()?;
        let buffered = Arc::new(AtomicUsize::new(0));
        let aborted = Arc::new(OnceLock::new());
        let format = config.format;
        let buffer_limit_bytes = config.buffer_limit_bytes;
        let (ops, receiver) = std::sync::mpsc::channel();
        let persister = Persister::new(
            session_dir.to_path_buf(),
            retain_audio,
            config,
            buffered.clone(),
            aborted.clone(),
        );
        let persistence = std::thread::spawn(move || persister.run(receiver));
        Ok(Self {
            format,
            dir,
            capture_started_at,
            start_ms: offset_ms,
            chunk_samples: 0,
            audio_start_ms: offset_ms,
            history: VecDeque::new(),
            history_samples: 0,
            chunk: None,
            archive,
            ops: Some(ops),
            persistence: Some(persistence),
            buffered,
            aborted,
            buffer_limit_bytes,
            recovered_audio,
        })
    }

    fn partial_path(&self) -> PathBuf {
        self.dir.join(format!(
            "{}-{}-{}.part",
            self.capture_started_at, self.start_ms, self.audio_start_ms
        ))
    }

    fn send(&self, op: PersistOp) -> Result<(), Error> {
        if let Some(error) = self.aborted.get() {
            return Err(std::io::Error::other(error.clone()).into());
        }
        self.ops
            .as_ref()
            .ok_or_else(|| std::io::Error::other(PERSISTENCE_STOPPED_ERROR))?
            .send(op)
            .map_err(|_| std::io::Error::other(PERSISTENCE_STOPPED_ERROR))?;
        Ok(())
    }

    /// Encoded audio waits in memory until the persistence thread saves it.
    /// Only a full buffer loses audio; flush tails at close are always kept.
    fn push(&self, target: Target, bytes: Vec<u8>, bounded: bool) -> Result<(), Error> {
        if let Some(error) = self.aborted.get() {
            return Err(std::io::Error::other(error.clone()).into());
        }
        if bytes.is_empty() {
            return Ok(());
        }
        if bounded && self.buffered.load(Ordering::Relaxed) + bytes.len() > self.buffer_limit_bytes
        {
            return Err(std::io::Error::other(BUFFER_FULL_ERROR).into());
        }
        let len = bytes.len();
        self.buffered.fetch_add(len, Ordering::Relaxed);
        if let Err(error) = self.send(PersistOp::Append { target, bytes }) {
            self.buffered.fetch_sub(len, Ordering::Relaxed);
            return Err(error);
        }
        Ok(())
    }

    #[cfg(test)]
    fn barrier(&self) -> Result<(), Error> {
        let (reply, done) = std::sync::mpsc::channel();
        self.send(PersistOp::Barrier(reply))?;
        done.recv()
            .map_err(|_| std::io::Error::other(PERSISTENCE_STOPPED_ERROR))?;
        Ok(())
    }

    pub fn write(&mut self, mic: &[f32], speaker: &[f32]) -> Result<(), Error> {
        if self.chunk.is_none() {
            self.audio_start_ms = self
                .start_ms
                .saturating_sub(self.history_samples as u64 * 1000 / SAMPLE_RATE as u64);
            self.send(PersistOp::OpenChunk {
                partial: self.partial_path(),
            })?;
            let mut chunk = Encoder::new(self.format)?;
            let mut history = Vec::new();
            for (mic, speaker) in &self.history {
                history.push(chunk.encode(mic, speaker)?);
            }
            self.chunk = Some(chunk);
            for bytes in history {
                self.push(Target::Chunk, bytes, true)?;
            }
        }
        // Frame-sized input and encoded output are the only in-memory audio.
        if let Some(archive) = &mut self.archive {
            let bytes = archive.encode(mic, speaker)?;
            self.push(Target::Archive, bytes, true)?;
        }
        let bytes = self.chunk.as_mut().unwrap().encode(mic, speaker)?;
        self.push(Target::Chunk, bytes, true)?;
        let frames = mic.len().max(speaker.len()) as u64;
        self.chunk_samples += frames;
        let limit = SAMPLE_RATE as usize * 2;
        let mic = mic[mic.len().saturating_sub(limit)..].to_vec();
        let speaker = speaker[speaker.len().saturating_sub(limit)..].to_vec();
        self.history_samples += mic.len().max(speaker.len());
        self.history.push_back((mic, speaker));
        while self.history_samples > limit {
            let (mic, speaker) = self.history.pop_front().unwrap();
            self.history_samples -= mic.len().max(speaker.len());
        }
        if self.chunk_samples >= CHUNK_SAMPLES {
            self.close_chunk()?;
        }
        Ok(())
    }

    // A chunk is published (renamed from .part) only after it is durable. The
    // persistence thread syncs and renames, so a slow disk never stalls
    // encoding, and an unpublished .part is recovered at the next startup.
    fn close_chunk(&mut self) -> Result<(), Error> {
        let Some(chunk) = self.chunk.take() else {
            return Ok(());
        };
        self.push(Target::Chunk, chunk.finish()?, false)?;
        let end_ms = self.start_ms + self.chunk_samples * 1000 / SAMPLE_RATE as u64;
        let ready = self.dir.join(format!(
            "{}-{}-{}-{}.{}",
            self.capture_started_at,
            self.start_ms,
            end_ms,
            self.audio_start_ms,
            self.format.extension()
        ));
        let closed = self.send(PersistOp::CloseChunk { ready });
        self.start_ms = end_ms;
        self.chunk_samples = 0;
        closed
    }

    pub fn finish(mut self) -> Result<(), Error> {
        let chunks = self.close_chunk();
        let archive = self
            .archive
            .take()
            .map(|archive| self.push(Target::Archive, archive.finish()?, false))
            .transpose();
        let sent = self.send(PersistOp::Finish);
        self.ops.take();
        let saved = self
            .persistence
            .take()
            .map(|persistence| {
                persistence
                    .join()
                    .map_err(|_| std::io::Error::other("audio persistence thread panicked"))?
                    .map_err(std::io::Error::other)
            })
            .transpose();
        chunks?;
        archive?;
        sent?;
        saved?;
        Ok(())
    }
}

fn check_storage(session_dir: &Path) -> std::io::Result<DiskSpace> {
    let canonical = session_dir.canonicalize()?;
    let disks = sysinfo::Disks::new_with_refreshed_list();
    let available = disks
        .list()
        .iter()
        .filter(|disk| {
            disk.mount_point()
                .canonicalize()
                .is_ok_and(|mount| canonical.starts_with(mount))
        })
        .max_by_key(|disk| disk.mount_point().components().count())
        .map(|disk| disk.available_space());
    let used = std::fs::read_dir(session_dir.join(RECOVERY_DIR))
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|entry| entry.metadata().ok())
        .map(|meta| meta.len())
        .sum::<u64>();
    storage_budget(available, used)
}

fn storage_budget(available: Option<u64>, used: u64) -> std::io::Result<DiskSpace> {
    if used >= RECOVERY_BUDGET_BYTES {
        return Err(std::io::Error::other(RECOVERY_FULL_ERROR));
    }
    Ok(
        if available.is_some_and(|bytes| bytes < DISK_RESERVE_BYTES) {
            DiskSpace::Low
        } else {
            DiskSpace::Ample
        },
    )
}

fn is_recovery_full(error: &std::io::Error) -> bool {
    error.to_string() == RECOVERY_FULL_ERROR
}

/// Publishes a chunk whose audio was let go as `<capture>-<start>-<end>-<start>.gap`, holding the
/// byte range of the main recording that covers it. That range starts where the chunk began,
/// without the chunk's overlap, so its start doubles as the audio start.
fn write_gap(
    ready: &Path,
    (from, to): (u64, u64),
    sync: fn(&File) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let stem = ready
        .file_stem()
        .and_then(|stem| stem.to_str())
        .ok_or_else(|| std::io::Error::other("Invalid recovery chunk"))?;
    let [capture, start, end, _] = stem.split('-').collect::<Vec<_>>()[..] else {
        return Err(std::io::Error::other("Invalid recovery chunk"));
    };
    let temporary = ready.with_extension("gap.tmp");
    let mut file = File::create(&temporary)?;
    file.write_all(format!("{from} {to}").as_bytes())?;
    sync(&file)?;
    std::fs::rename(
        &temporary,
        ready.with_file_name(format!("{capture}-{start}-{end}-{start}.gap")),
    )
}

/// Copies the stretch of the main recording that a `.gap` recovery entry stands for to `target`,
/// so it can be transcribed like any chunk. The recorder appends whole frames, so the
/// byte range is a playable file on its own.
pub fn write_gap_audio(gap: &Path, target: &Path) -> std::io::Result<()> {
    let invalid = || std::io::Error::other("Invalid recovery gap");
    let range = std::fs::read_to_string(gap)?;
    let (from, to) = range.split_once(' ').ok_or_else(invalid)?;
    let (from, to) = (
        from.parse::<u64>().map_err(|_| invalid())?,
        to.parse::<u64>().map_err(|_| invalid())?,
    );
    let session_dir = gap.parent().and_then(Path::parent).ok_or_else(invalid)?;
    let mut source = File::open(session_dir.join("audio.mp3"))
        .or_else(|_| File::open(session_dir.join("audio.aac")))?;
    source.seek(SeekFrom::Start(from))?;
    let mut output = File::create(target)?;
    let copied = std::io::copy(
        &mut std::io::Read::take(source, to.saturating_sub(from)),
        &mut output,
    )?;
    if copied != to.saturating_sub(from) {
        return Err(std::io::Error::other(
            "The recording no longer holds this audio",
        ));
    }
    output.sync_all()
}

/// The ending of the file a `.gap` entry is cut from, and so of the piece cut from it.
pub fn gap_extension(gap: &Path) -> &'static str {
    let session_dir = gap.parent().and_then(Path::parent);
    if session_dir.is_some_and(|dir| dir.join("audio.mp3").exists()) {
        "mp3"
    } else {
        "aac"
    }
}

/// Whether recovery had to save this piece half written: the recording stopped early there.
pub fn was_cut_off(piece: &Path) -> bool {
    piece.with_extension("cut").exists()
}

/// Turns each `.gap` cut from `audio.aac` into a piece of its own, before that file is replaced.
#[cfg(feature = "mp3")]
pub(crate) fn fill_gaps(session_dir: &Path) -> std::io::Result<()> {
    let dir = session_dir.join(RECOVERY_DIR);
    if !dir.try_exists()? {
        return Ok(());
    }
    for entry in std::fs::read_dir(&dir)? {
        let gap = entry?.path();
        if gap.extension().is_some_and(|extension| extension == "gap") {
            let temporary = gap.with_extension("gap.tmp");
            write_gap_audio(&gap, &temporary)?;
            std::fs::rename(&temporary, gap.with_extension("aac"))?;
            File::open(&dir)?.sync_all()?;
            std::fs::remove_file(&gap)?;
        }
    }
    Ok(())
}

pub fn list_recovery_chunks(session_dir: &Path) -> std::io::Result<Vec<RecoveryAudioChunk>> {
    list_recovery_chunks_after(session_dir, None)
}

/// The oldest page of recovery chunks strictly after `after` (a `(capture_started_at, start_ms)`
/// cursor), or the oldest page overall when `after` is `None`. Callers advance the cursor past
/// entries they have examined so a full page of unreadable chunks cannot block later ones.
pub fn list_recovery_chunks_after(
    session_dir: &Path,
    after: Option<(u64, u64)>,
) -> std::io::Result<Vec<RecoveryAudioChunk>> {
    let dir = session_dir.join(RECOVERY_DIR);
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut chunks = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let id = entry.file_name().to_string_lossy().into_owned();
        let Some(stem) = PIECE_EXTENSIONS.iter().find_map(|end| id.strip_suffix(end)) else {
            continue;
        };
        let parts: Vec<_> = stem.split('-').collect();
        if parts.len() != 4 {
            continue;
        }
        let (Ok(capture_started_at), Ok(start_ms), Ok(end_ms), Ok(audio_start_ms)) = (
            parts[0].parse::<u64>(),
            parts[1].parse::<u64>(),
            parts[2].parse::<u64>(),
            parts[3].parse::<u64>(),
        ) else {
            continue;
        };
        if let Some((cursor_started, cursor_start)) = after
            && (capture_started_at, start_ms) <= (cursor_started, cursor_start)
        {
            continue;
        }
        chunks.push(RecoveryAudioChunk {
            id,
            path: entry.path().to_string_lossy().into_owned(),
            capture_started_at,
            start_ms,
            end_ms,
            audio_start_ms,
        });
        // Keep metadata memory bounded while scanning large recovery directories.
        if chunks.len() >= 256 {
            chunks.sort_unstable_by_key(|chunk| (chunk.capture_started_at, chunk.start_ms));
            chunks.truncate(128);
        }
    }
    // A caller fetches only a bounded page of metadata, never the audio.
    chunks.sort_unstable_by_key(|chunk| (chunk.capture_started_at, chunk.start_ms));
    chunks.truncate(128);
    Ok(chunks)
}

pub fn acknowledge_recovery_chunk(session_dir: &Path, id: &str) -> std::io::Result<()> {
    if !PIECE_EXTENSIONS.iter().any(|end| id.ends_with(end))
        || !id.bytes().all(|c| {
            c.is_ascii_digit() || matches!(c, b'-' | b'.' | b'm' | b'p' | b'g' | b'a' | b'c')
        })
    {
        return Err(std::io::Error::other("Invalid recovery chunk"));
    }
    let piece = session_dir.join(RECOVERY_DIR).join(id);
    // The mark goes with its piece; one left behind names nothing.
    let _ = std::fs::remove_file(piece.with_extension("cut"));
    match std::fs::remove_file(piece) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

pub fn delete_capture_audio(session_dir: &Path) -> std::io::Result<()> {
    if !session_dir.try_exists()? {
        return Ok(());
    }
    for entry in std::fs::read_dir(session_dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name == RECOVERY_DIR {
            std::fs::remove_dir_all(entry.path())?;
        } else if (matches!(name.as_ref(), "audio.mp3.tmp" | "audio.wav.tmp")
            || ((name.starts_with("audio.") || name.starts_with("audio_"))
                && matches!(
                    entry.path().extension().and_then(|ext| ext.to_str()),
                    Some("wav" | "mp3" | "ogg" | "opus" | "m4a" | "flac" | "aac")
                )))
            && entry.file_type()?.is_file()
        {
            std::fs::remove_file(entry.path())?;
        }
    }
    match std::fs::remove_file(session_dir.join(DELETE_ON_STOP)) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// Deletes zero-retention audio only after every recovery chunk was acknowledged.
/// Returns `false` while chunks still wait for transcription.
/// Call only after the session's writer has stopped.
pub fn delete_transcribed_capture_audio(session_dir: &Path) -> std::io::Result<bool> {
    delete_transcribed_capture_audio_with(session_dir, delete_capture_audio)
}

/// Variant of [`delete_transcribed_capture_audio`] that delegates the final unlink to `delete`
/// once recovery chunks are confirmed empty.
pub fn delete_transcribed_capture_audio_with(
    session_dir: &Path,
    delete: impl FnOnce(&Path) -> std::io::Result<()>,
) -> std::io::Result<bool> {
    recover_partial_chunks(session_dir)?;
    if has_pending_recovery_audio(session_dir)? {
        return Ok(false);
    }
    delete(session_dir)?;
    Ok(true)
}

/// Published chunks or unfinished audio that could not be decoded yet.
fn has_pending_recovery_audio(session_dir: &Path) -> std::io::Result<bool> {
    if !list_recovery_chunks(session_dir)?.is_empty() {
        return Ok(true);
    }
    let entries = match std::fs::read_dir(session_dir.join(RECOVERY_DIR)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_file()
            && is_recovery_partial_name(&entry.file_name().to_string_lossy())
            && entry.metadata()?.len() > 0
            && partial_is_unreadable(&entry.path())
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn is_recovery_partial_name(name: &str) -> bool {
    name.strip_suffix(".part").is_some_and(|stem| {
        let parts: Vec<_> = stem.split('-').collect();
        parts.len() == 3 && parts.iter().all(|part| part.parse::<u64>().is_ok())
    })
}

fn partial_is_unreadable(path: &Path) -> bool {
    takeaway_audio_utils::source_from_path(path).is_err()
}

// Call only before a writer starts or during application startup. Active .part
// files must stay invisible to recovery workers until their writer closes them.
fn recover_partial_chunks(session_dir: &Path) -> std::io::Result<()> {
    let dir = session_dir.join(RECOVERY_DIR);
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let Some(stem) = name.strip_suffix(".part") else {
            continue;
        };
        let parts: Vec<_> = stem.split('-').collect();
        let [capture, start, audio_start] = parts.as_slice() else {
            continue;
        };
        let (Ok(capture), Ok(start), Ok(audio_start)) = (
            capture.parse::<u64>(),
            start.parse::<u64>(),
            audio_start.parse::<u64>(),
        ) else {
            continue;
        };
        let source = match takeaway_audio_utils::source_from_path(entry.path()) {
            Ok(source) => source,
            Err(error) => {
                tracing::warn!(?error, path = ?entry.path(), "partial_audio_unreadable");
                continue;
            }
        };
        let rate = u32::from(source.sample_rate()) as u64;
        let channels = u16::from(source.channels()) as u64;
        // Decode a stream to measure its playable tail without loading it into RAM.
        let end = audio_start.saturating_add(source.count() as u64 * 1000 / rate / channels);
        if end <= start {
            continue;
        }
        let extension = extension_of(&entry.path())?;
        let piece = dir.join(format!("{capture}-{start}-{end}-{audio_start}.{extension}"));
        // Before the rename, so a quit between the two marks it again.
        File::create(piece.with_extension("cut"))?.sync_all()?;
        std::fs::rename(entry.path(), piece)?;
    }
    Ok(())
}

pub fn recover_interrupted_captures(sessions_dir: &Path) -> std::io::Result<()> {
    recover_interrupted_captures_protected(sessions_dir, &HashSet::new())
}

/// Like [`recover_interrupted_captures`], but never unlinks playback audio for session directories
/// listed in `protected_sessions`: clears any stale `.delete-audio-on-stop` marker and recovers
/// partial chunks instead.
pub fn recover_interrupted_captures_protected(
    sessions_dir: &Path,
    protected_sessions: &HashSet<String>,
) -> std::io::Result<()> {
    recover_interrupted_captures_except(
        sessions_dir,
        &HashSet::new(),
        protected_sessions,
        &mut |_, _, _| {},
    )
    .map(|_| ())
}

pub fn recover_interrupted_captures_except(
    sessions_dir: &Path,
    active_sessions: &HashSet<String>,
    protected_sessions: &HashSet<String>,
    on_cleanup: &mut impl FnMut(&str, bool, &std::io::Result<()>),
) -> std::io::Result<bool> {
    if !sessions_dir.try_exists()? {
        return Ok(false);
    }
    let mut first_error = None;
    let mut deferred = false;
    for entry in std::fs::read_dir(sessions_dir)? {
        let result = (|| {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                return Ok(());
            }
            let dir = entry.path();
            let name = session_id_for_dir(entry.file_name().to_string_lossy().into_owned());
            if active_sessions.contains(&name) {
                deferred |= dir.join(DELETE_ON_STOP).try_exists()?;
                return Ok(());
            }
            if protected_sessions.contains(&name) {
                let stop_marker = dir.join(DELETE_ON_STOP);
                let result = if stop_marker.try_exists()? {
                    match std::fs::remove_file(&stop_marker) {
                        Ok(()) => recover_partial_chunks(&dir),
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                            recover_partial_chunks(&dir)
                        }
                        Err(error) => Err(error),
                    }
                } else {
                    recover_partial_chunks(&dir)
                };
                on_cleanup(&name, false, &result);
                return result;
            }
            if dir.join(DELETE_ON_STOP).try_exists()? {
                let result = delete_transcribed_capture_audio(&dir);
                let deleting = !matches!(result, Ok(false));
                let result = result.map(|_| ());
                on_cleanup(&name, deleting, &result);
                result
            } else if uuid::Uuid::parse_str(&name).is_ok() || dir.join(RECOVERY_DIR).is_dir() {
                // Imported notes keep non-UUID ids; a recovery folder marks a session either way.
                let result = recover_partial_chunks(&dir);
                on_cleanup(&name, false, &result);
                result
            } else {
                deferred |= recover_interrupted_captures_except(
                    &dir,
                    active_sessions,
                    protected_sessions,
                    on_cleanup,
                )?;
                Ok(())
            }
        })();
        if let Err(error) = result {
            tracing::warn!(?error, "interrupted_capture_cleanup_failed");
            first_error.get_or_insert(error);
        }
    }
    first_error.map_or(Ok(deferred), Err)
}

/// Same rule as `fs-sync-core`: Windows allows no `:` in a folder name.
pub fn session_dir_name(id: &str) -> Cow<'_, str> {
    if cfg!(windows) {
        id.replace(':', "-").into()
    } else {
        id.into()
    }
}

/// The id a session folder belongs to: `session_dir_name` the other way round.
fn session_id_for_dir(name: String) -> String {
    match name.strip_prefix("meeting-import-") {
        Some(rest) if cfg!(windows) => format!("meeting-import:{rest}"),
        _ => name,
    }
}

#[cfg(all(test, feature = "mp3"))]
mod tests {
    mod imported;
    mod second_take;
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    static RETAINED_SYNCS: AtomicUsize = AtomicUsize::new(0);
    static BARRIER_SYNCS: AtomicUsize = AtomicUsize::new(0);
    static OUTAGE: AtomicBool = AtomicBool::new(false);
    static FAILED_SYNCS: AtomicUsize = AtomicUsize::new(0);

    fn check_ok(_: &Path) -> std::io::Result<DiskSpace> {
        Ok(DiskSpace::Ample)
    }

    fn check_outage(_: &Path) -> std::io::Result<DiskSpace> {
        if OUTAGE.load(Ordering::SeqCst) {
            Err(std::io::Error::other("storage unavailable"))
        } else {
            Ok(DiskSpace::Ample)
        }
    }

    fn check_overflow_outage(_: &Path) -> std::io::Result<DiskSpace> {
        Err(std::io::Error::other("storage unavailable"))
    }

    fn check_low_disk(_: &Path) -> std::io::Result<DiskSpace> {
        Ok(DiskSpace::Low)
    }

    fn counted_retained_sync(file: &File) -> std::io::Result<()> {
        file.sync_all()?;
        RETAINED_SYNCS.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn counted_barrier_sync(file: &File) -> std::io::Result<()> {
        file.sync_all()?;
        BARRIER_SYNCS.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    static GATE_OPEN: AtomicBool = AtomicBool::new(false);
    static SYNC_STARTED: AtomicBool = AtomicBool::new(false);
    static SYNC_FINISHED: AtomicBool = AtomicBool::new(false);

    /// A sync that does not finish until the test opens the gate. The wait is bounded only so a
    /// bug fails the test rather than hanging it.
    fn gated_sync(file: &File) -> std::io::Result<()> {
        SYNC_STARTED.store(true, Ordering::SeqCst);
        let give_up = Instant::now() + Duration::from_secs(20);
        while !GATE_OPEN.load(Ordering::SeqCst) && Instant::now() < give_up {
            std::thread::sleep(Duration::from_millis(2));
        }
        let result = file.sync_all();
        SYNC_FINISHED.store(true, Ordering::SeqCst);
        result
    }

    fn fail_first_three_syncs(file: &File) -> std::io::Result<()> {
        if FAILED_SYNCS.fetch_add(1, Ordering::SeqCst) < 3 {
            Err(std::io::Error::other("temporary sync failure"))
        } else {
            file.sync_all()
        }
    }

    fn storage_full_sync(_: &File) -> std::io::Result<()> {
        Err(std::io::Error::from(std::io::ErrorKind::StorageFull))
    }

    fn test_config() -> PersistConfig {
        PersistConfig {
            format: Format::Mp3,
            check: check_ok,
            sync: File::sync_all,
            retry_interval: Duration::from_millis(20),
            finish_deadline: Duration::from_millis(200),
            buffer_limit_bytes: AUDIO_BUFFER_LIMIT_BYTES,
            on_health: Arc::new(|_| {}),
        }
    }

    fn new_sink(
        session_dir: &Path,
        capture_started_at: u64,
        offset_ms: u64,
        retain_audio: bool,
    ) -> Result<ChunkedSink, Error> {
        ChunkedSink::new(
            session_dir,
            capture_started_at,
            offset_ms,
            retain_audio,
            false,
            test_config(),
        )
    }

    #[test]
    fn retained_chunk_publication_syncs_the_archive_and_the_chunk() {
        RETAINED_SYNCS.store(0, Ordering::SeqCst);
        let dir = tempfile::tempdir().unwrap();
        let mut config = test_config();
        config.sync = counted_retained_sync;
        let mut sink = ChunkedSink::new(dir.path(), 123, 0, true, false, config).unwrap();
        write_one_chunk(&mut sink);
        sink.barrier().unwrap();

        assert_eq!(RETAINED_SYNCS.load(Ordering::SeqCst), 2);
        assert_eq!(list_recovery_chunks(dir.path()).unwrap().len(), 1);
        sink.finish().unwrap();
    }

    #[test]
    fn compressed_chunks_are_readable_and_acknowledged_independently_of_archive() {
        BARRIER_SYNCS.store(0, Ordering::SeqCst);
        let dir = tempfile::tempdir().unwrap();
        let mut config = test_config();
        config.sync = counted_barrier_sync;
        let mut sink = ChunkedSink::new(dir.path(), 123, 0, true, false, config).unwrap();
        for _ in 0..61 {
            sink.write(
                &vec![0.1; SAMPLE_RATE as usize],
                &vec![0.2; SAMPLE_RATE as usize],
            )
            .unwrap();
        }
        sink.barrier().unwrap();
        assert_eq!(BARRIER_SYNCS.load(Ordering::SeqCst), 4);
        let chunks = list_recovery_chunks(dir.path()).unwrap();
        assert_eq!(chunks.len(), 1);
        assert_eq!((chunks[0].start_ms, chunks[0].end_ms), (0, 60_000));
        let wav = dir.path().join("decoded.wav");
        takeaway_mp3::decode_to_wav(Path::new(&chunks[0].path), &wav).unwrap();
        assert!(hound::WavReader::open(wav).unwrap().duration() >= SAMPLE_RATE * 59);
        acknowledge_recovery_chunk(dir.path(), &chunks[0].id).unwrap();
        sink.finish().unwrap();
        assert_eq!(list_recovery_chunks(dir.path()).unwrap().len(), 1);
        assert!(dir.path().join("audio.mp3").metadata().unwrap().len() < 2_000_000);
    }

    fn write_one_chunk(sink: &mut ChunkedSink) {
        let samples = vec![0.1; SAMPLE_RATE as usize];
        for _ in 0..60 {
            sink.write(&samples, &samples).unwrap();
        }
    }

    /// The order of events, not a time limit: while a chunk's sync is still under way the writer
    /// has already returned and the chunk is not yet published; once it finishes, both chunks are.
    #[test]
    fn slow_chunk_sync_neither_blocks_the_writer_nor_publishes_early() {
        GATE_OPEN.store(false, Ordering::SeqCst);
        SYNC_STARTED.store(false, Ordering::SeqCst);
        SYNC_FINISHED.store(false, Ordering::SeqCst);
        let dir = tempfile::tempdir().unwrap();
        let mut config = test_config();
        config.sync = gated_sync;
        config.finish_deadline = Duration::from_secs(30);
        let mut sink = ChunkedSink::new(dir.path(), 123, 0, false, false, config).unwrap();
        write_one_chunk(&mut sink);
        // The writer came back while the sync had not finished: it did not wait for it.
        assert!(
            !SYNC_FINISHED.load(Ordering::SeqCst),
            "the writer waited for the chunk's sync"
        );
        // Wait for the sync to be under way, so the next check is made while it is.
        let give_up = Instant::now() + Duration::from_secs(20);
        while !SYNC_STARTED.load(Ordering::SeqCst) && Instant::now() < give_up {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(
            SYNC_STARTED.load(Ordering::SeqCst),
            "the sync never started"
        );
        assert!(
            !SYNC_FINISHED.load(Ordering::SeqCst)
                && list_recovery_chunks(dir.path()).unwrap().is_empty(),
            "the chunk was published before its sync finished"
        );
        GATE_OPEN.store(true, Ordering::SeqCst);
        sink.write(&[0.1; 160], &[0.1; 160]).unwrap();
        sink.finish().unwrap();
        let chunks = list_recovery_chunks(dir.path()).unwrap();
        assert_eq!(chunks.len(), 2);
        assert_eq!((chunks[0].start_ms, chunks[0].end_ms), (0, 60_000));
        assert!(
            std::fs::read_dir(dir.path().join(RECOVERY_DIR))
                .unwrap()
                .all(|e| e.unwrap().path().extension().unwrap() == "mp3")
        );
    }

    #[test]
    fn failed_chunk_sync_is_retried_without_losing_audio() {
        FAILED_SYNCS.store(0, Ordering::SeqCst);
        let dir = tempfile::tempdir().unwrap();
        let mut config = test_config();
        config.sync = fail_first_three_syncs;
        let mut sink = ChunkedSink::new(dir.path(), 123, 0, false, false, config).unwrap();
        write_one_chunk(&mut sink);
        let samples = vec![0.1; SAMPLE_RATE as usize];
        for _ in 0..3 {
            sink.write(&samples, &samples).unwrap();
        }
        sink.barrier().unwrap();
        let chunks = list_recovery_chunks(dir.path()).unwrap();
        assert_eq!(chunks.len(), 1);
        let wav = dir.path().join("decoded.wav");
        takeaway_mp3::decode_to_wav(Path::new(&chunks[0].path), &wav).unwrap();
        assert!(hound::WavReader::open(wav).unwrap().duration() >= SAMPLE_RATE * 59);
        sink.finish().unwrap();
    }

    #[test]
    fn low_disk_keeps_saving_audio_and_warns() {
        let dir = tempfile::tempdir().unwrap();
        let health = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut config = test_config();
        config.check = check_low_disk;
        let reported = Arc::clone(&health);
        config.on_health = Arc::new(move |event| {
            reported.lock().unwrap().push(match event {
                StorageHealth::Delayed(_) => "Delayed",
                StorageHealth::Resumed => "Resumed",
                StorageHealth::DiskLow => "DiskLow",
                StorageHealth::DiskOk => "DiskOk",
            });
        });
        let mut sink = ChunkedSink::new(dir.path(), 123, 0, false, false, config).unwrap();
        let samples = vec![0.1; SAMPLE_RATE as usize];
        for _ in 0..61 {
            sink.write(&samples, &samples).unwrap();
        }
        sink.barrier().unwrap();

        assert_eq!(list_recovery_chunks(dir.path()).unwrap().len(), 1);
        assert_eq!(*health.lock().unwrap(), vec!["DiskLow"]);
        sink.finish().unwrap();
    }

    #[test]
    fn full_disk_aborts_saving_without_buffering() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = test_config();
        config.sync = storage_full_sync;
        let mut sink = ChunkedSink::new(dir.path(), 123, 0, false, false, config).unwrap();
        let buffered = Arc::clone(&sink.buffered);
        let samples = vec![0.1; SAMPLE_RATE as usize];
        let mut write_error = None;
        for _ in 0..300 {
            if let Err(error) = sink.write(&samples, &samples) {
                write_error = Some(error.to_string());
                break;
            }
        }

        assert!(
            write_error
                .as_deref()
                .is_some_and(|error| error.contains(DISK_FULL_ERROR))
        );
        let started = Instant::now();
        let finish = sink.finish();
        assert_eq!(finish.unwrap_err().to_string(), DISK_FULL_ERROR);
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(buffered.load(Ordering::Relaxed), 0);
        assert!(list_recovery_chunks(dir.path()).unwrap().is_empty());
    }

    static DISK_FILLED: AtomicBool = AtomicBool::new(false);

    fn fills_up_sync(file: &File) -> std::io::Result<()> {
        if DISK_FILLED.load(Ordering::SeqCst) {
            return storage_full_sync(file);
        }
        file.sync_all()
    }

    #[test]
    fn audio_saved_before_the_disk_fills_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = test_config();
        config.sync = fills_up_sync;
        let mut sink = ChunkedSink::new(dir.path(), 123, 0, false, false, config).unwrap();
        let samples = vec![0.1; SAMPLE_RATE as usize];
        for _ in 0..61 {
            sink.write(&samples, &samples).unwrap();
        }
        sink.barrier().unwrap();
        let saved = list_recovery_chunks(dir.path()).unwrap().len();
        assert_eq!(saved, 1);

        DISK_FILLED.store(true, Ordering::SeqCst);
        assert!((0..300).any(|_| sink.write(&samples, &samples).is_err()));
        assert_eq!(sink.finish().unwrap_err().to_string(), DISK_FULL_ERROR);
        assert_eq!(list_recovery_chunks(dir.path()).unwrap().len(), saved);
    }

    #[test]
    fn storage_outage_buffers_audio_and_publishes_it_in_order_after_recovery() {
        OUTAGE.store(true, Ordering::SeqCst);
        let dir = tempfile::tempdir().unwrap();
        let health = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut config = test_config();
        config.check = check_outage;
        config.buffer_limit_bytes = 64 * 1024 * 1024;
        let reported = Arc::clone(&health);
        config.on_health = Arc::new(move |event| {
            reported.lock().unwrap().push(match event {
                StorageHealth::Delayed(_) => "Delayed",
                StorageHealth::Resumed => "Resumed",
                StorageHealth::DiskLow => "DiskLow",
                StorageHealth::DiskOk => "DiskOk",
            });
        });
        let mut sink = ChunkedSink::new(dir.path(), 123, 0, true, false, config).unwrap();
        let samples = vec![0.1; SAMPLE_RATE as usize];
        sink.write(&samples, &samples).unwrap();
        for _ in 0..100 {
            if health.lock().unwrap().as_slice() == ["Delayed"] {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(*health.lock().unwrap(), vec!["Delayed"]);
        for _ in 1..150 {
            sink.write(&samples, &samples).unwrap();
        }
        assert!(list_recovery_chunks(dir.path()).unwrap().is_empty());
        OUTAGE.store(false, Ordering::SeqCst);
        sink.barrier().unwrap();
        let chunks = list_recovery_chunks(dir.path()).unwrap();
        assert_eq!(chunks.len(), 2);
        assert_eq!((chunks[0].start_ms, chunks[0].end_ms), (0, 60_000));
        assert_eq!(
            (
                chunks[1].start_ms,
                chunks[1].end_ms,
                chunks[1].audio_start_ms
            ),
            (60_000, 120_000, 58_000)
        );
        assert_eq!(*health.lock().unwrap(), vec!["Delayed", "Resumed"]);
        sink.finish().unwrap();
        let chunks = list_recovery_chunks(dir.path()).unwrap();
        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks[2].start_ms, 120_000);
        let wav = dir.path().join("archive.wav");
        takeaway_mp3::decode_to_wav(&dir.path().join("audio.mp3"), &wav).unwrap();
        assert!(hound::WavReader::open(wav).unwrap().duration() >= SAMPLE_RATE * 149);
    }

    fn check_recovery_full(_: &Path) -> std::io::Result<DiskSpace> {
        storage_budget(None, RECOVERY_BUDGET_BYTES)
    }

    #[test]
    fn full_recovery_budget_records_gaps_and_keeps_saving_the_recording() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = test_config();
        config.check = check_recovery_full;
        let mut sink = ChunkedSink::new(dir.path(), 123, 0, true, false, config).unwrap();
        let samples = vec![0.1; SAMPLE_RATE as usize];
        for _ in 0..130 {
            sink.write(&samples, &samples).unwrap();
        }
        sink.barrier().unwrap();
        assert_eq!(
            sink.buffered.load(Ordering::Relaxed),
            0,
            "no chunk audio waits in memory"
        );
        sink.finish().unwrap();

        let gaps = list_recovery_chunks(dir.path()).unwrap();
        let spans: Vec<_> = gaps
            .iter()
            .map(|gap| (gap.start_ms, gap.end_ms, gap.audio_start_ms))
            .collect();
        assert_eq!(
            spans,
            [
                (0, 60_000, 0),
                (60_000, 120_000, 60_000),
                (120_000, 130_000, 120_000)
            ]
        );
        assert!(gaps.iter().all(|gap| gap.id.ends_with(".gap")));
        let files: Vec<_> = std::fs::read_dir(dir.path().join(RECOVERY_DIR))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(
            files.len(),
            3,
            "no chunk audio or temporary files are left: {files:?}"
        );

        // A gap's stretch of the main recording plays as the minute it stands for.
        let audio = dir.path().join("gap.mp3");
        write_gap_audio(Path::new(&gaps[1].path), &audio).unwrap();
        let wav = dir.path().join("gap.wav");
        takeaway_mp3::decode_to_wav(&audio, &wav).unwrap();
        let samples = hound::WavReader::open(wav).unwrap().duration();
        assert!((SAMPLE_RATE * 59..=SAMPLE_RATE * 61).contains(&samples));

        let wav = dir.path().join("archive.wav");
        takeaway_mp3::decode_to_wav(&dir.path().join("audio.mp3"), &wav).unwrap();
        assert!(hound::WavReader::open(wav).unwrap().duration() >= SAMPLE_RATE * 129);
        acknowledge_recovery_chunk(dir.path(), &gaps[0].id).unwrap();
        assert_eq!(list_recovery_chunks(dir.path()).unwrap().len(), 2);
    }

    #[test]
    fn full_recovery_budget_keeps_saving_chunks_without_a_main_recording() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = test_config();
        config.check = check_recovery_full;
        let mut sink = ChunkedSink::new(dir.path(), 123, 0, false, false, config).unwrap();
        let samples = vec![0.1; SAMPLE_RATE as usize];
        for _ in 0..70 {
            sink.write(&samples, &samples).unwrap();
        }
        sink.finish().unwrap();
        let chunks = list_recovery_chunks(dir.path()).unwrap();
        assert_eq!(chunks.len(), 2);
        assert!(chunks.iter().all(|chunk| chunk.id.ends_with(".mp3")));
    }

    #[test]
    fn buffer_overflow_fails_the_writer_and_finish_reports_unsaved_audio() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = test_config();
        config.check = check_overflow_outage;
        config.buffer_limit_bytes = 256 * 1024;
        let mut sink = ChunkedSink::new(dir.path(), 123, 0, false, false, config).unwrap();
        let samples = vec![0.1; SAMPLE_RATE as usize];
        let mut write_error = None;
        for _ in 0..600 {
            if let Err(error) = sink.write(&samples, &samples) {
                write_error = Some(error.to_string());
                break;
            }
        }
        let started = Instant::now();
        let finish = sink.finish();
        assert!(
            write_error
                .as_deref()
                .is_some_and(|error| error.contains(BUFFER_FULL_ERROR))
        );
        assert!(finish.is_err());
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(list_recovery_chunks(dir.path()).unwrap().is_empty());
    }

    #[test]
    fn zero_retention_removes_unacknowledged_chunks_and_old_audio() {
        let dir = tempfile::tempdir().unwrap();
        let mut sink = new_sink(dir.path(), 123, 0, false).unwrap();
        sink.write(&vec![0.1; SAMPLE_RATE as usize], &[]).unwrap();
        sink.finish().unwrap();
        std::fs::write(dir.path().join("audio.recovery-old.wav"), b"old").unwrap();
        std::fs::write(dir.path().join("audio.mp3.tmp"), b"old conversion").unwrap();
        std::fs::write(dir.path().join("note.md"), b"keep").unwrap();
        delete_capture_audio(dir.path()).unwrap();
        assert!(list_recovery_chunks(dir.path()).unwrap().is_empty());
        assert!(!dir.path().join("audio.recovery-old.wav").exists());
        assert!(!dir.path().join("audio.mp3.tmp").exists());
        assert!(dir.path().join("note.md").exists());
    }

    #[test]
    fn zero_retention_keeps_untranscribed_chunks_until_acknowledged() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join(uuid::Uuid::new_v4().to_string());
        let mut sink = new_sink(&dir, 123, 0, false).unwrap();
        sink.write(&vec![0.1; SAMPLE_RATE as usize], &[]).unwrap();
        sink.finish().unwrap();
        assert!(!delete_transcribed_capture_audio(&dir).unwrap());
        let part = dir.join(RECOVERY_DIR).join("123-60000-60000.part");
        std::fs::write(&part, b"unpublished").unwrap();
        let chunks = list_recovery_chunks(&dir).unwrap();
        for chunk in &chunks {
            acknowledge_recovery_chunk(&dir, &chunk.id).unwrap();
        }
        assert!(!delete_transcribed_capture_audio(&dir).unwrap());
        assert!(part.exists());
        std::fs::write(&part, b"").unwrap();
        assert!(delete_transcribed_capture_audio(&dir).unwrap());
        assert!(!part.exists());
        let mut sink = new_sink(&dir, 124, 0, false).unwrap();
        sink.write(&vec![0.1; SAMPLE_RATE as usize], &[]).unwrap();
        sink.finish().unwrap();
        recover_interrupted_captures(root.path()).unwrap();
        let chunks = list_recovery_chunks(&dir).unwrap();
        assert_eq!(chunks.len(), 1);
        acknowledge_recovery_chunk(&dir, &chunks[0].id).unwrap();
        assert!(delete_transcribed_capture_audio(&dir).unwrap());
        assert!(!dir.join(RECOVERY_DIR).exists());
        assert!(!dir.join(DELETE_ON_STOP).exists());
    }

    #[test]
    fn later_capture_appends_to_untranscribed_zero_retention_audio() {
        let dir = tempfile::tempdir().unwrap();
        let mut sink = new_sink(dir.path(), 123, 0, false).unwrap();
        sink.write(&vec![0.1; SAMPLE_RATE as usize], &[]).unwrap();
        sink.finish().unwrap();
        let mut sink = new_sink(dir.path(), 200_000, 1_000, true).unwrap();
        sink.write(&vec![0.1; SAMPLE_RATE as usize], &[]).unwrap();
        sink.finish().unwrap();
        let chunks = list_recovery_chunks(dir.path()).unwrap();
        assert_eq!(
            chunks
                .iter()
                .map(|chunk| chunk.capture_started_at)
                .collect::<Vec<_>>(),
            vec![123, 200_000]
        );
        assert!(!dir.path().join(DELETE_ON_STOP).exists());
    }

    #[test]
    fn hour_long_capture_keeps_a_readable_tail_with_bounded_recovery_storage() {
        let dir = tempfile::tempdir().unwrap();
        let mut sink = new_sink(dir.path(), 123, 0, false).unwrap();
        let samples = vec![0.1; SAMPLE_RATE as usize];
        for second in 1..=3661 {
            sink.write(&samples, &samples).unwrap();
            assert!(sink.history_samples <= SAMPLE_RATE as usize * 2);
            if second % 60 == 0 {
                sink.barrier().unwrap();
                let chunks = list_recovery_chunks(dir.path()).unwrap();
                assert_eq!(chunks.len(), 1);
                assert_eq!(chunks[0].end_ms, second * 1000);
                acknowledge_recovery_chunk(dir.path(), &chunks[0].id).unwrap();
            }
        }
        sink.finish().unwrap();
        let chunks = list_recovery_chunks(dir.path()).unwrap();
        assert_eq!(chunks.len(), 1);
        assert_eq!(
            (chunks[0].start_ms, chunks[0].end_ms),
            (3_660_000, 3_661_000)
        );
        let decoded = dir.path().join("tail.wav");
        takeaway_mp3::decode_to_wav(Path::new(&chunks[0].path), &decoded).unwrap();
        assert!(hound::WavReader::open(decoded).unwrap().duration() >= SAMPLE_RATE);
    }

    #[test]
    fn list_recovery_chunks_after_advances_past_a_full_page() {
        let dir = tempfile::tempdir().unwrap();
        let recovery = dir.path().join(RECOVERY_DIR);
        std::fs::create_dir_all(&recovery).unwrap();
        // 130 chunks sharing one capture start, ordered by start_ms.
        for index in 0..130 {
            let start = index * 1_000;
            std::fs::write(
                recovery.join(format!("500-{start}-{}-{start}.mp3", start + 1_000)),
                b"",
            )
            .unwrap();
        }
        let first = list_recovery_chunks(dir.path()).unwrap();
        assert_eq!(first.len(), 128);
        let cursor = (
            first.last().unwrap().capture_started_at,
            first.last().unwrap().start_ms,
        );
        let rest = list_recovery_chunks_after(dir.path(), Some(cursor)).unwrap();
        assert_eq!(rest.len(), 2);
        assert!(
            rest.iter()
                .all(|chunk| (chunk.capture_started_at, chunk.start_ms) > cursor)
        );
    }

    /// A real process death: the child records, then aborts with nothing closed.
    #[test]
    fn a_meeting_survives_the_app_being_killed_and_reopened() {
        const CHILD: &str = "TAKEAWAY_TEST_KILLED_RECORDING";
        const THIS: &str = "chunks::tests::a_meeting_survives_the_app_being_killed_and_reopened";
        if let Some(dir) = std::env::var_os(CHILD) {
            let mut sink = new_sink(Path::new(&dir), 123, 0, true).unwrap();
            let samples = vec![0.1; SAMPLE_RATE as usize];
            for _ in 0..70 {
                sink.write(&samples, &samples).unwrap();
            }
            sink.barrier().unwrap();
            std::process::abort();
        }
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join(uuid::Uuid::new_v4().to_string());
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", THIS])
            .env(CHILD, &dir)
            .status()
            .unwrap();
        assert!(
            !status.success(),
            "the child should have died mid-recording"
        );

        recover_interrupted_captures(root.path()).unwrap();
        let chunks = list_recovery_chunks(&dir).unwrap();
        assert_eq!(chunks.len(), 2);
        assert!(chunks[1].end_ms >= 69_000, "{}", chunks[1].end_ms);
    }

    #[test]
    fn startup_recovers_a_playable_partial_chunk_with_its_overlap_offset() {
        let uuid = uuid::Uuid::new_v4().to_string();
        recovers_a_partial_chunk(&uuid);
        let imported = Path::new("Clients").join(session_dir_name("meeting-import:abc").as_ref());
        recovers_a_partial_chunk(imported.to_str().unwrap());
    }

    /// Seconds and channels of an MP3 file.
    #[cfg(feature = "mp3-mono")]
    fn played(path: &Path) -> (f64, u16) {
        use takeaway_audio_utils::Source;
        let source = takeaway_audio_utils::source_from_path(path).unwrap();
        let (rate, channels) = (
            u32::from(source.sample_rate()),
            u16::from(source.channels()),
        );
        let seconds = source.count() as f64 / f64::from(rate) / f64::from(channels);
        (seconds, channels)
    }

    #[cfg(feature = "mp3-mono")]
    #[test]
    fn mono_mp3_killed_halfway_is_recovered_whole_and_joins() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join(uuid::Uuid::new_v4().to_string());
        let config = PersistConfig::new(Format::Mp3Mono, Arc::new(|_| {}));
        let mut sink = ChunkedSink::new(&dir, 123, 0, true, false, config).unwrap();
        let samples = vec![0.1; SAMPLE_RATE as usize];
        for _ in 0..70 {
            sink.write(&samples, &samples).unwrap();
        }
        sink.barrier().unwrap();
        sink.chunk.take();
        sink.archive.take();
        sink.ops.take();
        assert!(sink.persistence.take().unwrap().join().unwrap().is_err());
        drop(sink);
        recover_interrupted_captures(root.path()).unwrap();

        let chunks = list_recovery_chunks(&dir).unwrap();
        assert_eq!(chunks.len(), 2);
        assert!(!was_cut_off(Path::new(&chunks[0].path)));
        assert!(was_cut_off(Path::new(&chunks[1].path)));

        let joined = root.path().join("joined.mp3");
        let mut bytes = std::fs::read(&chunks[0].path).unwrap();
        bytes.extend(std::fs::read(&chunks[1].path).unwrap());
        std::fs::write(&joined, bytes).unwrap();
        let (first, second) = (
            played(Path::new(&chunks[0].path)).0,
            played(Path::new(&chunks[1].path)).0,
        );
        let (whole, channels) = played(&joined);
        assert_eq!(channels, 1);
        assert!(
            (whole - first - second).abs() < 0.2,
            "{whole} {first} {second}"
        );
        let (kept, channels) = played(&dir.join("audio.mp3"));
        assert_eq!(channels, 1);
        assert!((69.0..=70.2).contains(&kept), "{kept}");

        acknowledge_recovery_chunk(&dir, &chunks[1].id).unwrap();
        assert!(!was_cut_off(Path::new(&chunks[1].path)));
    }

    fn recovers_a_partial_chunk(name: &str) {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join(name);
        let mut sink = new_sink(&dir, 123, 0, true).unwrap();
        let samples = vec![0.1; SAMPLE_RATE as usize];
        for _ in 0..70 {
            sink.write(&samples, &samples).unwrap();
        }
        sink.barrier().unwrap();
        assert_eq!(list_recovery_chunks(&dir).unwrap().len(), 1);
        sink.chunk.take();
        sink.archive.take();
        sink.ops.take();
        assert!(sink.persistence.take().unwrap().join().unwrap().is_err());
        drop(sink);
        recover_interrupted_captures(root.path()).unwrap();
        let chunks = list_recovery_chunks(&dir).unwrap();
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[1].start_ms, 60_000);
        assert_eq!(chunks[1].audio_start_ms, 58_000);
        assert!((69_000..=70_100).contains(&chunks[1].end_ms));
        assert!(
            takeaway_audio_utils::source_from_path(&chunks[1].path)
                .unwrap()
                .count()
                > 0
        );
    }

    #[test]
    fn partial_recovery_failure_reports_its_session() {
        let root = tempfile::tempdir().unwrap();
        let session_id = uuid::Uuid::new_v4().to_string();
        let dir = root.path().join(&session_id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(RECOVERY_DIR), b"not a directory").unwrap();
        let mut failures = Vec::new();
        assert!(
            recover_interrupted_captures_except(
                root.path(),
                &HashSet::new(),
                &HashSet::new(),
                &mut |id, deleting, result| {
                    assert!(!deleting);
                    if result.is_err() {
                        failures.push(id.to_string());
                    }
                },
            )
            .is_err()
        );
        assert_eq!(failures, vec![session_id]);
    }

    #[test]
    fn cleanup_continues_after_a_session_cannot_be_deleted() {
        let root = tempfile::tempdir().unwrap();
        let broken = root.path().join(uuid::Uuid::new_v4().to_string());
        let zero = root.path().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(broken.join(DELETE_ON_STOP)).unwrap();
        std::fs::create_dir_all(&zero).unwrap();
        std::fs::write(zero.join(DELETE_ON_STOP), b"").unwrap();
        std::fs::write(zero.join("audio.mp3"), b"private").unwrap();
        assert!(recover_interrupted_captures(root.path()).is_err());
        assert!(!zero.join("audio.mp3").exists());
        assert!(broken.join(DELETE_ON_STOP).exists());
    }

    #[test]
    fn storage_budget_reports_low_disk_and_preserves_the_recovery_budget() {
        assert_eq!(
            storage_budget(Some(DISK_RESERVE_BYTES - 1), 0).unwrap(),
            DiskSpace::Low
        );
        assert_eq!(
            storage_budget(Some(DISK_RESERVE_BYTES), 0).unwrap(),
            DiskSpace::Ample
        );
        assert!(storage_budget(Some(u64::MAX), RECOVERY_BUDGET_BYTES).is_err());
    }

    #[test]
    fn startup_removes_only_interrupted_zero_retention_recordings() {
        let dir = tempfile::tempdir().unwrap();
        let zero = dir.path().join(uuid::Uuid::new_v4().to_string());
        let retained = dir.path().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(zero.join(RECOVERY_DIR)).unwrap();
        std::fs::create_dir_all(&retained).unwrap();
        std::fs::write(zero.join(DELETE_ON_STOP), b"").unwrap();
        std::fs::write(
            zero.join(RECOVERY_DIR).join("unfinished.part"),
            b"private audio",
        )
        .unwrap();
        std::fs::write(retained.join("audio.mp3"), b"keep").unwrap();
        recover_interrupted_captures(dir.path()).unwrap();
        assert!(!zero.join(RECOVERY_DIR).exists());
        assert_eq!(std::fs::read(retained.join("audio.mp3")).unwrap(), b"keep");
    }
}
