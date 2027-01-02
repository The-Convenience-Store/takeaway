//! The shared core as a Kotlin class calls it: open, one call that returns text, close.
//! Kotlin side: `ai.theconveniencestore.takeaway.core.TakeawayCore`.

use std::ffi::{CStr, CString, c_char};
use std::sync::{PoisonError, RwLock};

use ios_core::{
    TakeawayCore, takeaway_close, takeaway_list_notes, takeaway_open, takeaway_string_free,
};
use jni::JNIEnv;
use jni::objects::{JObject, JString};
use jni::sys::{jint, jstring};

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

/// The one core: a second on the same folders would take a running recording for a broken one.
static CORE: RwLock<Option<Core>> = RwLock::new(None);

struct Core(*mut TakeawayCore);
// The core's calls may come from any thread; `CORE` keeps `close` from running beside them.
unsafe impl Send for Core {}
unsafe impl Sync for Core {}

/// Does nothing when the core is already open.
fn open(application_support: &str, documents: &str) -> Result<(), String> {
    let mut core = CORE.write().unwrap_or_else(PoisonError::into_inner);
    if core.is_some() {
        return Ok(());
    }
    let path = |value: &str| CString::new(value).map_err(|error| error.to_string());
    let (support, documents) = (path(application_support)?, path(documents)?);
    let mut error = std::ptr::null_mut();
    let opened = unsafe { takeaway_open(support.as_ptr(), documents.as_ptr(), &mut error) };
    if opened.is_null() {
        return Err(owned(error));
    }
    *core = Some(Core(opened));
    Ok(())
}

fn list_notes(limit: u32, offset: u32) -> Result<String, String> {
    let core = CORE.read().unwrap_or_else(PoisonError::into_inner);
    let core = core.as_ref().ok_or("the core is not open")?;
    unwrapped(&owned(unsafe {
        takeaway_list_notes(core.0, limit, offset)
    }))
}

/// Waits for the calls under way. Does nothing when the core is not open.
fn close() {
    let mut core = CORE.write().unwrap_or_else(PoisonError::into_inner);
    if let Some(core) = core.take() {
        unsafe { takeaway_close(core.0) };
    }
}

/// Throws `error` in Kotlin and returns what the caller will not look at.
fn thrown<T: Default>(env: &mut JNIEnv, result: Result<T, String>) -> T {
    result.unwrap_or_else(|error| {
        // It fails only when an exception is already on its way.
        let _ = env.throw_new("java/lang/RuntimeException", error);
        T::default()
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_ai_theconveniencestore_takeaway_core_TakeawayCore_open(
    mut env: JNIEnv,
    _this: JObject,
    application_support: JString,
    documents: JString,
) {
    let mut path = |value: &JString| {
        env.get_string(value)
            .map(String::from)
            .map_err(|error| error.to_string())
    };
    let opened = path(&application_support)
        .and_then(|support| Ok((support, path(&documents)?)))
        .and_then(|(support, documents)| open(&support, &documents));
    thrown(&mut env, opened)
}

/// A JSON array of notes, newest first.
#[unsafe(no_mangle)]
pub extern "system" fn Java_ai_theconveniencestore_takeaway_core_TakeawayCore_listNotes(
    mut env: JNIEnv,
    _this: JObject,
    limit: jint,
    offset: jint,
) -> jstring {
    // Kotlin has no unsigned numbers; a negative one asks for nothing.
    let (limit, offset) = (limit.max(0) as u32, offset.max(0) as u32);
    let text = list_notes(limit, offset).and_then(|notes| {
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
) {
    close();
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, mpsc};

    use super::*;

    /// There is one core, so the tests take turns.
    static TURN: Mutex<()> = Mutex::new(());

    /// A closed core, and an empty folder with the two the app would pass.
    fn fresh() -> (std::sync::MutexGuard<'static, ()>, tempfile::TempDir) {
        let turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
        close();
        (turn, tempfile::tempdir().unwrap())
    }

    fn open_in(container: &tempfile::TempDir, name: &str) -> Result<(), String> {
        let folder = |part: &str| {
            let path = container.path().join(name).join(part);
            std::fs::create_dir_all(&path).unwrap();
            path.to_str().unwrap().to_string()
        };
        open(&folder("support"), &folder("documents"))
    }

    fn not_open() -> Result<String, String> {
        Err("the core is not open".into())
    }

    #[test]
    fn a_call_after_close_is_an_error_and_closing_twice_does_nothing() {
        let (_turn, container) = fresh();
        assert_eq!(list_notes(10, 0), not_open());
        open_in(&container, "one").unwrap();
        assert_eq!(list_notes(10, 0), Ok("[]".into()));
        close();
        assert_eq!(list_notes(10, 0), not_open());
        close();
        // Folders that can't be used come back as an error too.
        std::fs::write(container.path().join("file"), b"").unwrap();
        let blocked = container.path().join("file/inside");
        let blocked = blocked.to_str().unwrap();
        assert!(open(blocked, blocked).is_err());
    }

    #[test]
    fn an_error_reply_from_the_core_is_an_error() {
        assert_eq!(unwrapped(r#"{"error":"no"}"#), Err("no".into()));
    }

    #[test]
    fn a_second_open_keeps_the_first() {
        let (_turn, container) = fresh();
        open_in(&container, "one").unwrap();
        open_in(&container, "two").unwrap();
        let second = container.path().join("two/support");
        assert_eq!(std::fs::read_dir(second).unwrap().count(), 0);
        close();
    }

    #[test]
    fn close_waits_for_a_thread_that_is_listing() {
        let (_turn, container) = fresh();
        open_in(&container, "one").unwrap();
        let (listed, first) = mpsc::channel();
        let listing = std::thread::spawn(move || {
            loop {
                match list_notes(10, 0) {
                    Ok(notes) => assert_eq!(notes, "[]"),
                    Err(error) => return error,
                }
                let _ = listed.send(());
            }
        });
        first.recv().unwrap();
        close();
        assert_eq!(listing.join().unwrap(), "the core is not open");
    }
}
