//! The shared core as a Kotlin class calls it: open, one call that returns text, close.
//! Kotlin side: `ai.theconveniencestore.takeaway.core.TakeawayCore`.

use std::ffi::{CStr, CString, c_char};

use ios_core::{
    TakeawayCore, takeaway_close, takeaway_list_notes, takeaway_open, takeaway_string_free,
};
use jni::JNIEnv;
use jni::objects::{JObject, JString};
use jni::sys::{jint, jlong, jstring};

/// Takes a string the core returned, and frees it.
fn owned(string: *mut c_char) -> String {
    if string.is_null() {
        return String::new();
    }
    let text = unsafe { CStr::from_ptr(string) }
        .to_string_lossy()
        .into_owned();
    unsafe { takeaway_string_free(string) };
    text
}

/// The core answers `{"ok": ...}` or `{"error": "..."}`; Kotlin gets the first or an exception.
fn unwrapped(reply: &str) -> Result<String, String> {
    let mut reply: serde_json::Value =
        serde_json::from_str(reply).map_err(|error| error.to_string())?;
    match reply.get("error").and_then(|error| error.as_str()) {
        Some(error) => Err(error.to_string()),
        None => Ok(reply["ok"].take().to_string()),
    }
}

fn open(application_support: &str, documents: &str) -> Result<*mut TakeawayCore, String> {
    let path = |value: &str| CString::new(value).map_err(|error| error.to_string());
    let (support, documents) = (path(application_support)?, path(documents)?);
    let mut error = std::ptr::null_mut();
    let core = unsafe { takeaway_open(support.as_ptr(), documents.as_ptr(), &mut error) };
    if core.is_null() {
        return Err(owned(error));
    }
    Ok(core)
}

/// # Safety
/// `core` is null or came from `open` and is not closed.
unsafe fn list_notes(core: *const TakeawayCore, limit: u32, offset: u32) -> Result<String, String> {
    unwrapped(&owned(unsafe { takeaway_list_notes(core, limit, offset) }))
}

/// Throws `error` in Kotlin and returns what the caller will not look at.
fn thrown<T: Default>(env: &mut JNIEnv, result: Result<T, String>) -> T {
    result.unwrap_or_else(|error| {
        // It fails only when an exception is already on its way.
        let _ = env.throw_new("java/lang/RuntimeException", error);
        T::default()
    })
}

/// The handle to pass to the other calls. Close it once, after every other call has returned.
#[unsafe(no_mangle)]
pub extern "system" fn Java_ai_theconveniencestore_takeaway_core_TakeawayCore_open(
    mut env: JNIEnv,
    _this: JObject,
    application_support: JString,
    documents: JString,
) -> jlong {
    let mut path = |value: &JString| {
        env.get_string(value)
            .map(String::from)
            .map_err(|error| error.to_string())
    };
    let opened = path(&application_support)
        .and_then(|support| Ok((support, path(&documents)?)))
        .and_then(|(support, documents)| open(&support, &documents))
        .map(|core| core as jlong);
    thrown(&mut env, opened)
}

/// A JSON array of notes, newest first.
#[unsafe(no_mangle)]
pub extern "system" fn Java_ai_theconveniencestore_takeaway_core_TakeawayCore_listNotes(
    mut env: JNIEnv,
    _this: JObject,
    handle: jlong,
    limit: jint,
    offset: jint,
) -> jstring {
    // Kotlin has no unsigned numbers; a negative one asks for nothing.
    let (limit, offset) = (limit.max(0) as u32, offset.max(0) as u32);
    let notes = unsafe { list_notes(handle as *const TakeawayCore, limit, offset) };
    let text = notes.and_then(|notes| {
        env.new_string(notes)
            .map(|text| text.into_raw() as usize)
            .map_err(|error| error.to_string())
    });
    thrown(&mut env, text) as jstring
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_ai_theconveniencestore_takeaway_core_TakeawayCore_close(
    _env: JNIEnv,
    _this: JObject,
    handle: jlong,
) {
    unsafe { takeaway_close(handle as *mut TakeawayCore) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_lists_and_closes_and_an_error_comes_back_as_one() {
        let container = tempfile::tempdir().unwrap();
        let folder = |name: &str| {
            let path = container.path().join(name);
            std::fs::create_dir_all(&path).unwrap();
            path.to_str().unwrap().to_string()
        };
        let core = open(&folder("support"), &folder("documents")).unwrap();
        assert_eq!(unsafe { list_notes(core, 10, 0) }, Ok("[]".into()));
        unsafe { takeaway_close(core) };

        assert_eq!(
            unsafe { list_notes(std::ptr::null(), 10, 0) },
            Err("the core is not open".into())
        );
        std::fs::write(container.path().join("file"), b"").unwrap();
        let blocked = container.path().join("file/inside");
        assert!(open(blocked.to_str().unwrap(), &folder("documents")).is_err());
    }
}
