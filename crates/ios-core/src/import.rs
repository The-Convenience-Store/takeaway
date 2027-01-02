//! A recording shared from another app, saved as if the phone had recorded it.

use std::ffi::c_char;
use std::io::Read;
use std::path::Path;

use serde_json::Value;
use takeaway_audio_utils::Source;

use crate::recorder::Recording;
use crate::{TakeawayCore, borrowed, now_ms, optional, reply, text};

impl TakeawayCore {
    /// The new note's id, or null for a file that can't be read in full, which trying again won't
    /// mend. An error is something that may pass. The note is made only once all the sound is saved,
    /// so a failure or an app killed half way leaves nothing that would be sent.
    // shortcut: an app killed half way leaves that sound on disk with no note; sweep such folders
    // once it is seen to happen.
    fn import_audio(&self, path: &Path, title: &str) -> Result<Value, String> {
        // Held throughout: recovery, which renames half-written pieces, waits on it.
        let recording = self.recording();
        if recording.is_some() {
            return Err("stop the recording first".into());
        }
        let id = uuid::Uuid::new_v4().to_string();
        let saved = self.save_audio(path, &id).and_then(|readable| {
            if readable {
                self.new_note(&id, title, self.account_id(false), true)?;
            }
            Ok(readable)
        });
        if !matches!(saved, Ok(true)) {
            // Nothing is there when the file could not even be opened.
            let _ = std::fs::remove_dir_all(self.sessions.join(&id));
        }
        saved.map(|readable| if readable { id.into() } else { Value::Null })
    }

    /// False when the file is not sound, or stops well short of the length it gives.
    fn save_audio(&self, path: &Path, id: &str) -> Result<bool, String> {
        std::fs::File::open(path).map_err(text)?;
        let Ok(mut samples) = takeaway_audio_utils::whole_source_from_path(path) else {
            return Ok(false);
        };
        let channels = usize::from(u16::from(samples.channels()));
        let rate = u32::from(samples.sample_rate());
        // Only these containers state how long they are. For an MP3 or raw AAC it can be a guess from
        // the first frames, far off either way, so what was heard is all there is.
        let mut start = [0; 8];
        std::fs::File::open(path)
            .and_then(|mut file| file.read_exact(&mut start))
            .map_err(text)?;
        let states_length =
            matches!(&start[..4], b"RIFF" | b"FORM") || &start[4..] == b"ftyp".as_slice();
        let length = samples.total_duration().filter(|_| states_length);
        let mut recording = Recording::new(&self.sessions, id.into(), now_ms(), 0);
        let mut heard = 0;
        let mut written = Ok(());
        while written.is_ok() {
            // A second at a time, mixed down to the one channel the recorder keeps.
            let block: Vec<f32> = samples
                .by_ref()
                .take(rate as usize * channels)
                .collect::<Vec<_>>()
                .chunks(channels)
                .map(|frame| frame.iter().sum::<f32>() / frame.len() as f32)
                .collect();
            if block.is_empty() {
                break;
            }
            heard += block.len() as u64;
            written = recording.write(&block, rate, heard * 1000 / u64::from(rate));
        }
        // A second and a fiftieth of slack: a compressed file's stated length is not exact.
        let short = length.is_some_and(|length| {
            (heard as f64 / f64::from(rate)) < length.as_secs_f64() * 0.98 - 1.0
        });
        // Finished whatever happened: it waits for the writer, which would otherwise bring back
        // the folder a refused file's removal takes away.
        let finished = recording.finish();
        written?;
        if heard == 0 || short {
            return Ok(false);
        }
        finished?;
        Ok(true)
    }
}

/// # Safety
/// `core` is null or came from `takeaway_open` and is not closed; `path` and `title` are null or
/// NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn takeaway_import_audio(
    core: *const TakeawayCore,
    path: *const c_char,
    title: *const c_char,
) -> *mut c_char {
    reply((|| {
        let core = unsafe { core.as_ref() }.ok_or("the core is not open")?;
        let path = unsafe { borrowed(path) }?.to_str().map_err(text)?;
        let title = unsafe { optional(title) }?.unwrap_or_default();
        core.import_audio(Path::new(path), title)
    })())
}
