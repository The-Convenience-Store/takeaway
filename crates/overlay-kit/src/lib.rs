//! macOS interaction helpers: main-thread dispatch, synthetic key chords, and temporary
//! pasteboard contents. Consumers own app-specific policy such as key codes. Empty on other
//! platforms.

#[cfg(target_os = "macos")]
pub mod macos;
