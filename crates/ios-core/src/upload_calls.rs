//! The C calls behind `swift/Uploader.swift`.

use std::collections::HashSet;
use std::ffi::c_char;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::uploads::Upload;
use crate::{TakeawayCore, borrowed, reply, text};

/// # Safety
/// `value` is null or a NUL-terminated string that outlives the result.
unsafe fn string<'a>(value: *const c_char) -> Result<&'a str, String> {
    unsafe { borrowed(value) }?.to_str().map_err(text)
}

/// # Safety
/// `core` is null or came from `takeaway_open` and is not closed; `in_flight` is null or
/// NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn takeaway_pending_uploads(
    core: *const TakeawayCore,
    in_flight: *const c_char,
) -> *mut c_char {
    reply((|| -> Result<Value, String> {
        let core = unsafe { core.as_ref() }.ok_or("the core is not open")?;
        let in_flight: HashSet<String> =
            serde_json::from_str(unsafe { string(in_flight) }?).map_err(text)?;
        let uploads = core.pending_uploads(&in_flight)?;
        Ok(uploads
            .into_iter()
            .map(|upload| {
                json!({
                    "note_id": upload.note_id,
                    "name": upload.name,
                    "file": upload.file,
                    "content_type": upload
                        .file
                        .as_deref()
                        .map(content_type),
                    "retranscribe": upload.retranscribe,
                })
            })
            .collect())
    })())
}

/// # Safety
/// `core` is null or came from `takeaway_open` and is not closed; the strings are null or
/// NUL-terminated; `body` is null or readable for `length` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn takeaway_upload_answered(
    core: *const TakeawayCore,
    note_id: *const c_char,
    name: *const c_char,
    sent_file: bool,
    status: u16,
    body: *const u8,
    length: usize,
) -> *mut c_char {
    let body: &[u8] = if body.is_null() {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(body, length) }
    };
    reply((|| -> Result<Value, String> {
        let core = unsafe { core.as_ref() }.ok_or("the core is not open")?;
        // Only these three and whether a file went are read back.
        let upload = Upload {
            note_id: unsafe { string(note_id) }?.into(),
            name: unsafe { string(name) }?.into(),
            file: sent_file.then(PathBuf::new),
            retranscribe: false,
        };
        Ok(core.answered(&upload, status, body)?.word().into())
    })())
}

/// A piece that can't be read is taken to be what this build saves: a missing type would fail the
/// whole list for a caller that expects text.
pub(crate) fn content_type(file: &Path) -> &'static str {
    takeaway_recording_store::content_type(file).unwrap_or(if cfg!(feature = "mp3") {
        "audio/mpeg"
    } else {
        "audio/aac"
    })
}
