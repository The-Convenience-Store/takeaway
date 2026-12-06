#[cfg(target_os = "macos")]
mod macos;

#[cfg(target_os = "macos")]
pub use macos::*;

#[cfg(target_os = "linux")]
mod linux;

#[cfg(target_os = "linux")]
pub use linux::*;

#[cfg(target_os = "windows")]
mod windows;

#[cfg(target_os = "windows")]
pub use windows::*;

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
pub fn list_installed_apps() -> Vec<InstalledApp> {
    Vec::new()
}

const SELF_BUNDLE_IDS: &[&str] = &[
    "ai.theconveniencestore.takeaway.dev",
    "ai.theconveniencestore.takeaway.stable",
    "ai.theconveniencestore.takeaway.staging",
    "ai.theconveniencestore.takeaway.nightly",
];

const SELF_APP_NAMES: &[&str] = &[
    "takeaway",
    "takeaway dev",
    "takeaway staging",
    "takeaway nightly",
];

const SELF_APP_PATH_SEGMENTS: &[&str] = &[
    "/takeaway.app/",
    "/takeaway staging.app/",
    "/takeaway nightly.app/",
];

// ALSA clients routed through PipeWire or PulseAudio are named after the
// process, not the app: Takeaway's own microphone capture on Linux shows up as
// "PipeWire ALSA [takeaway]" (or "ALSA plug-in [takeaway]" on PulseAudio), with no
// process binary to fall back on.
const ALSA_CLIENT_NAME_PREFIXES: &[&str] = &["pipewire alsa [", "alsa plug-in ["];

fn alsa_client_process_name(value: &str) -> Option<String> {
    ALSA_CLIENT_NAME_PREFIXES
        .iter()
        .find_map(|prefix| value.strip_prefix(prefix))
        .and_then(|rest| rest.strip_suffix(']'))
        .map(|process| process.replace('-', " "))
}

fn is_self_app(app: &InstalledApp) -> bool {
    let id = app.id.to_lowercase();
    let name = app.name.to_lowercase();

    SELF_BUNDLE_IDS.contains(&id.as_str())
        || SELF_APP_NAMES.contains(&name.as_str())
        || [id.as_str(), name.as_str()]
            .into_iter()
            .filter_map(alsa_client_process_name)
            .any(|process| SELF_APP_NAMES.contains(&process.as_str()))
        || SELF_APP_PATH_SEGMENTS
            .iter()
            .any(|segment| id.contains(segment))
}

pub fn list_mic_using_apps() -> Result<Vec<InstalledApp>, crate::Error> {
    let apps = {
        #[cfg(target_os = "macos")]
        {
            macos::list_mic_using_apps()?
        }
        #[cfg(target_os = "linux")]
        {
            linux::list_mic_using_apps()?
        }
        #[cfg(target_os = "windows")]
        {
            windows::list_mic_using_apps()?
        }

        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        {
            Vec::<InstalledApp>::new()
        }
    };

    Ok(apps.into_iter().filter(|app| !is_self_app(app)).collect())
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, specta::Type)]
pub struct InstalledApp {
    pub id: String,
    pub name: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(id: &str, name: &str) -> InstalledApp {
        InstalledApp {
            id: id.to_string(),
            name: name.to_string(),
        }
    }

    #[test]
    fn is_self_app_matches_only_takeaway_identities() {
        for (id, name, expected) in [
            ("ai.theconveniencestore.takeaway.stable", "Takeaway", true),
            ("ai.theconveniencestore.takeaway.unlisted", "Takeaway", true),
            ("pid:42", "Takeaway", true),
            ("pid:43", "Takeaway Nightly", true),
            ("pid:44", "Takeaway Staging", true),
            (
                "/Applications/Takeaway.app/Contents/MacOS/takeaway",
                "Unknown",
                true,
            ),
            (
                "/Applications/Takeaway Nightly.app/Contents/MacOS/Takeaway Nightly",
                "Unknown",
                true,
            ),
            ("PipeWire ALSA [takeaway]", "PipeWire ALSA [takeaway]", true),
            (
                "PipeWire ALSA [takeaway-nightly]",
                "PipeWire ALSA [takeaway-nightly]",
                true,
            ),
            ("ALSA plug-in [takeaway]", "ALSA plug-in [takeaway]", true),
            (
                "PipeWire ALSA [takeaway-dev]",
                "PipeWire ALSA [takeaway-dev]",
                true,
            ),
            ("PipeWire ALSA [teams]", "PipeWire ALSA [teams]", false),
            (
                "PipeWire ALSA [takeaway]x",
                "PipeWire ALSA [takeaway]x",
                false,
            ),
            ("PipeWire ALSA [charm]", "PipeWire ALSA [charm]", false),
            ("com.adobe.character-animator", "Character Animator", false),
            (
                "/Applications/Chart.app/Contents/MacOS/Chart",
                "Chart",
                false,
            ),
        ] {
            assert_eq!(
                is_self_app(&app(id, name)),
                expected,
                "is_self_app({id:?}, {name:?})"
            );
        }
    }
}
