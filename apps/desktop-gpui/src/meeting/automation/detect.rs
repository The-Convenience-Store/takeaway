//! Meeting detection: an app counts as a meeting once it has used the microphone for the detection delay, at most
//! once per app every ten minutes, unless it is excluded or Do Not Disturb pauses alerts.

use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

use super::apps::{self, MicApp, NearbyEvent};

const COOLDOWN: Duration = Duration::from_secs(10 * 60);
const DEFAULT_THRESHOLD_SECS: u64 = 15;

/// Apps never treated as meetings unless the user includes them.
pub const DEFAULT_IGNORED: &[&str] = &[
    // Takeaway
    "ai.theconveniencestore.takeaway.dev",
    "ai.theconveniencestore.takeaway.stable",
    "ai.theconveniencestore.takeaway.nightly",
    "ai.theconveniencestore.takeaway.staging",
    // Dictation
    "com.electron.wispr-flow",
    "com.seewillow.WillowMac",
    "com.superduper.superwhisper",
    "com.prakashjoshipax.VoiceInk",
    "com.goodsnooze.macwhisper",
    "com.descript.beachcube",
    "com.apple.VoiceMemos",
    "com.electron.aqua-voice",
    // macOS's own Siri and dictation listeners, which report without an app bundle.
    "corespeechd",
    "com.apple.corespeechd",
    "assistantd",
    "com.apple.assistantd",
    "com.apple.Siri",
    "com.apple.SpeechRecognitionCore.speechrecognitiond",
    "localspeechrecognition",
    "com.apple.DictationIM",
    // IDE
    "dev.warp.Warp-Stable",
    "com.exafunction.windsurf",
    "com.microsoft.VSCode",
    "com.todesktop.230313mzl4w4u92",
    // Screen recording
    "so.cap.desktop",
    "so.cap.desktop.dev",
    "com.timpler.screenstudio",
    "com.loom.desktop",
    "com.obsproject.obs-studio",
    "pl.maketheweb.cleanshotx",
    "com.getcleanshot.app-setapp",
    "com.wulkano.kap",
    "com.wulkano.kap.helper",
    "net.telestream.screenflow10",
    "com.techsmith.camtasia",
    "com.techsmith.camtasia2024",
    "com.TechSmith.Snagit",
    "com.TechSmith.Snagit2024",
    "com.apple.QuickTimePlayerX",
    "com.apple.screenshot.launcher",
    // AI assistants
    "com.openai.chat",
    "com.openai.codex",
    "com.anthropic.claudefordesktop",
    // Other
    "com.raycast.macos",
    "com.apple.garageband10",
    "com.apple.Sound-Settings.extension",
];

/// The Notifications settings detection reads.
#[derive(Clone, Debug, PartialEq)]
pub struct Policy {
    /// `notification_detect`: whether microphone activity is watched at all.
    pub enabled: bool,
    pub respect_dnd: bool,
    pub ignored: HashSet<String>,
    pub included: HashSet<String>,
    pub threshold: Duration,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            enabled: true,
            respect_dnd: false,
            ignored: HashSet::new(),
            included: HashSet::new(),
            threshold: Duration::from_secs(DEFAULT_THRESHOLD_SECS),
        }
    }
}

impl Policy {
    pub fn tracks(&self, app_id: &str) -> bool {
        !self.ignored.contains(app_id)
            && (self.included.contains(app_id) || !DEFAULT_IGNORED.contains(&app_id))
    }
}

/// Apple's speech services, and processes with no app behind them. These never ask, even if
/// the user once ignored and restored one.
fn never_asks(id: &str) -> bool {
    let id_lower = id.to_lowercase();
    let apple = id_lower.starts_with("com.apple.") || !id_lower.contains(['.', '/']);
    let speech = ["speech", "siri", "dictation", "assistantd"]
        .iter()
        .any(|word| id_lower.contains(word));
    // macOS reports a bare executable by its path; the iPhone call service is one.
    let bare = cfg!(target_os = "macos") && id.starts_with('/') && !id.ends_with("/avconferenced");
    apple && speech || bare || id.starts_with("pid:")
}

/// Whether an app holding the microphone is worth asking about: a call app, a browser on a
/// meeting page or during a calendar meeting, or one the user added. `meeting_page` reads the
/// browser's windows, so it is only asked of browsers.
pub fn asks(
    app: &MicApp,
    policy: &Policy,
    event: Option<&NearbyEvent>,
    meeting_page: impl FnOnce() -> Option<bool>,
) -> bool {
    if never_asks(&app.id) {
        return false;
    }
    if policy.included.contains(&app.id) || apps::is_call_app(app) {
        return true;
    }
    // `None`: pages can't be read, so a calendar event with a link stands in.
    apps::is_browser(app)
        && meeting_page().unwrap_or_else(|| {
            event.is_some_and(|event| {
                !event.meeting_link.is_empty()
                    || apps::browser_platform(std::slice::from_ref(app), Some(event)).is_some()
            })
        })
}

#[derive(Default)]
pub struct Detection {
    timers: HashMap<String, (Instant, MicApp)>,
    cooldowns: HashMap<String, Instant>,
}

impl Detection {
    /// Starts the detection delay for newly active apps that are watched and not cooling down.
    pub fn mic_started(&mut self, apps: &[MicApp], policy: &Policy, now: Instant) {
        if !policy.enabled {
            return;
        }
        self.cooldowns
            .retain(|_, fired| now.saturating_duration_since(*fired) < COOLDOWN);
        for app in apps {
            if policy.tracks(&app.id)
                && !self.timers.contains_key(&app.id)
                && !self.cooldowns.contains_key(&app.id)
            {
                self.timers
                    .insert(app.id.clone(), (now + policy.threshold, app.clone()));
            }
        }
    }

    /// Lets every app be detected again straight away.
    pub fn forget_cooldowns(&mut self) {
        self.cooldowns.clear();
    }

    pub fn mic_stopped(&mut self, apps: &[MicApp]) {
        for app in apps {
            self.timers.remove(&app.id);
        }
    }

    pub fn next_deadline(&self) -> Option<Instant> {
        self.timers.values().map(|(deadline, _)| *deadline).min()
    }

    /// Apps whose delay elapsed. Each starts its cooldown even when the policy then
    /// suppresses the alert.
    pub fn due(
        &mut self,
        now: Instant,
        policy: &Policy,
        do_not_disturb: impl Fn() -> bool,
    ) -> Vec<MicApp> {
        let due: Vec<String> = self
            .timers
            .iter()
            .filter(|(_, (deadline, _))| *deadline <= now)
            .map(|(id, _)| id.clone())
            .collect();
        let mut detected = Vec::new();
        for id in due {
            let Some((_, app)) = self.timers.remove(&id) else {
                continue;
            };
            self.cooldowns.insert(id, now);
            if policy.enabled && !(policy.respect_dnd && do_not_disturb()) {
                detected.push(app);
            }
        }
        detected
    }
}

/// A stored JSON list of app ids such as `ignored_platforms`.
pub fn parse_ids(text: &str) -> Vec<String> {
    serde_json::from_str::<Vec<serde_json::Value>>(text)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|item| item.as_str().map(str::to_owned))
        .collect()
}

fn excluded(id: &str, ignored: &[String], included: &[String]) -> bool {
    ignored.iter().any(|known| known == id)
        || (DEFAULT_IGNORED.contains(&id) && !included.iter().any(|known| known == id))
}

/// The settings badges: every user-excluded app, plus default-excluded apps that are installed
/// and not re-included.
pub fn excluded_ids(installed: &[MicApp], ignored: &[String], included: &[String]) -> Vec<String> {
    let mut ids = Vec::new();
    for id in ignored {
        if !ids.contains(id) {
            ids.push(id.clone());
        }
    }
    for id in DEFAULT_IGNORED {
        if installed.iter().any(|app| app.id == *id)
            && excluded(id, ignored, included)
            && !ids.iter().any(|known| known == id)
        {
            ids.push((*id).to_owned());
        }
    }
    ids
}

/// Installed apps that can still be excluded and match the search.
pub fn excludable(
    installed: &[MicApp],
    ignored: &[String],
    included: &[String],
    query: &str,
) -> Vec<MicApp> {
    let query = query.trim().to_lowercase();
    installed
        .iter()
        .filter(|app| {
            app.name.to_lowercase().contains(&query) && !excluded(&app.id, ignored, included)
        })
        .cloned()
        .collect()
}

/// Toggles an ignored app and returns the new `(ignored, included)` lists. Re-including an
/// app records it as included, so it is asked about even if it is not a known call app.
pub fn toggle_excluded(
    id: &str,
    ignored: &[String],
    included: &[String],
) -> (Vec<String>, Vec<String>) {
    let default = DEFAULT_IGNORED.contains(&id);
    let mut ignored = ignored.to_vec();
    let mut included = included.to_vec();
    if excluded(id, &ignored, &included) {
        ignored.retain(|known| known != id);
        included.push(id.to_owned());
    } else {
        if !default {
            ignored.push(id.to_owned());
        }
        included.retain(|known| known != id);
    }
    (ignored, included)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zoom() -> MicApp {
        MicApp::new("us.zoom.xos", "zoom.us")
    }

    #[test]
    fn detection_waits_for_the_delay_and_then_cools_down_for_ten_minutes() {
        let policy = Policy {
            threshold: Duration::from_secs(5),
            ..Policy::default()
        };
        let start = Instant::now();
        let mut detection = Detection::default();
        detection.mic_started(&[zoom()], &policy, start);
        assert!(
            detection
                .due(start + Duration::from_secs(4), &policy, || false)
                .is_empty()
        );
        assert_eq!(
            detection.due(start + Duration::from_secs(5), &policy, || false),
            vec![zoom()]
        );
        detection.mic_started(&[zoom()], &policy, start + Duration::from_secs(60));
        assert_eq!(detection.next_deadline(), None);
        let later = start + Duration::from_secs(5) + COOLDOWN;
        detection.mic_started(&[zoom()], &policy, later);
        assert_eq!(
            detection.next_deadline(),
            Some(later + Duration::from_secs(5))
        );
        detection.mic_stopped(&[zoom()]);
        assert_eq!(detection.next_deadline(), None);
    }

    #[test]
    fn excluded_apps_and_do_not_disturb_suppress_detection() {
        let start = Instant::now();
        let vscode = MicApp::new("com.microsoft.VSCode", "Code");
        let mut policy = Policy {
            ignored: HashSet::from(["us.zoom.xos".to_owned()]),
            ..Policy::default()
        };
        let mut detection = Detection::default();
        detection.mic_started(&[zoom(), vscode.clone()], &policy, start);
        assert_eq!(detection.next_deadline(), None);
        policy.included.insert(vscode.id.clone());
        policy.respect_dnd = true;
        detection.mic_started(std::slice::from_ref(&vscode), &policy, start);
        let due = start + policy.threshold;
        assert!(detection.due(due, &policy, || true).is_empty());
        // The suppressed alert still started the cooldown.
        detection.mic_started(&[vscode], &policy, due);
        assert_eq!(detection.next_deadline(), None);
    }
    #[test]
    fn re_including_a_default_excluded_app_lets_detection_watch_it() {
        let vscode = "com.microsoft.VSCode";
        let (ignored, included) = toggle_excluded(vscode, &[], &[]);
        assert!(ignored.is_empty());
        assert_eq!(included, vec![vscode.to_owned()]);
        let policy = Policy {
            ignored: ignored.iter().cloned().collect(),
            included: included.iter().cloned().collect(),
            ..Policy::default()
        };
        assert!(policy.tracks(vscode));
        let (ignored, included) = toggle_excluded(vscode, &ignored, &included);
        assert!(ignored.is_empty() && included.is_empty());
        let (ignored, included) = toggle_excluded("us.zoom.xos", &ignored, &included);
        assert_eq!(ignored, vec!["us.zoom.xos".to_owned()]);
        let (ignored, included) = toggle_excluded("us.zoom.xos", &ignored, &included);
        assert!(ignored.is_empty());
        assert_eq!(included, vec!["us.zoom.xos".to_owned()]);
    }

    #[test]
    fn speech_services_and_processes_without_an_app_never_ask() {
        let mut ids = vec![
            "corespeechd",
            "com.apple.corespeechd",
            "com.apple.CoreSpeech",
            "com.apple.SpeechRecognitionCore.speechrecognitiond",
            "localspeechrecognition",
            "com.apple.assistantd",
            "com.apple.Siri",
            "com.apple.DictationIM",
            "pid:42",
        ];
        if cfg!(target_os = "macos") {
            ids.push("/opt/homebrew/bin/ffmpeg");
        }
        let policy = Policy {
            included: ids.iter().map(|id| (*id).to_owned()).collect(),
            ..Policy::default()
        };
        for id in ids {
            // Even under a call app's name.
            assert!(
                !asks(&MicApp::new(id, "Zoom"), &policy, None, || Some(true)),
                "{id}"
            );
        }
        let phone = MicApp::new("/usr/libexec/avconferenced", "iPhone Call");
        assert!(asks(&phone, &Policy::default(), None, || Some(false)));
    }

    #[test]
    fn only_calls_meeting_pages_meetings_and_added_apps_are_asked_about() {
        let policy = Policy::default();
        let chrome = MicApp::new("com.google.Chrome", "Google Chrome");
        let unknown = MicApp::new("com.apple.Terminal", "Terminal");
        let meeting = NearbyEvent {
            participant_names: vec!["Ana".into()],
            ..NearbyEvent::default()
        };
        let focus = NearbyEvent {
            title: "Focus time".into(),
            ..NearbyEvent::default()
        };
        assert!(asks(&zoom(), &policy, None, || Some(false)));
        assert!(asks(&chrome, &policy, None, || Some(true)));
        assert!(!asks(&chrome, &policy, Some(&meeting), || Some(false)));
        let linked = NearbyEvent {
            meeting_link: "https://meet.google.com/abc-defg-hij".into(),
            ..NearbyEvent::default()
        };
        assert!(!asks(&chrome, &policy, Some(&linked), || Some(false)));
        assert!(asks(&chrome, &policy, Some(&linked), || None));
        assert!(!asks(&chrome, &policy, Some(&meeting), || None));
        assert!(!asks(&chrome, &policy, None, || Some(false)));
        assert!(!asks(&chrome, &policy, Some(&focus), || Some(false)));
        assert!(!asks(&unknown, &policy, Some(&meeting), || Some(true)));
        for id in DEFAULT_IGNORED {
            assert!(!asks(
                &MicApp::new(*id, "app"),
                &policy,
                Some(&meeting),
                || Some(true)
            ));
        }
        let added = Policy {
            included: HashSet::from([unknown.id.clone()]),
            ..Policy::default()
        };
        assert!(asks(&unknown, &added, None, || Some(false)));
    }

    #[test]
    fn dictating_in_an_ordinary_app_never_asks() {
        let policy = Policy::default();
        let app = MicApp::new("com.example.assistant", "Assistant");
        let meeting = NearbyEvent {
            participant_names: vec!["Ana".into()],
            ..NearbyEvent::default()
        };
        assert!(!asks(&app, &policy, None, || Some(true)));
        assert!(!asks(&app, &policy, Some(&meeting), || Some(true)));
    }

    #[test]
    fn dictation_apps_terminals_voice_memos_and_idle_browsers_never_ask() {
        let policy = Policy::default();
        let event = NearbyEvent {
            participant_names: vec!["Ana".into()],
            ..NearbyEvent::default()
        };
        for id in [
            "com.anthropic.claudefordesktop",
            "com.anthropic.claudefordesktop.helper",
            "com.apple.Terminal",
            "com.googlecode.iterm2",
            "dev.warp.Warp-Stable",
            "com.mitchellh.ghostty",
            "/usr/local/bin/claude",
            "com.apple.VoiceMemos",
        ] {
            let app = MicApp::new(id, id);
            assert!(!asks(&app, &policy, Some(&event), || Some(true)), "{id}");
        }
        for id in [
            "com.google.Chrome",
            "com.apple.Safari",
            "org.mozilla.firefox",
        ] {
            let app = MicApp::new(id, id);
            assert!(!asks(&app, &policy, None, || Some(false)), "{id}");
            assert!(!asks(&app, &policy, Some(&event), || Some(false)), "{id}");
            assert!(!asks(&app, &policy, None, || None), "{id}");
        }
    }

    #[test]
    fn sleep_forgets_cooldowns_so_a_rejoin_is_detected() {
        let policy = Policy::default();
        let start = Instant::now();
        let mut detection = Detection::default();
        detection.mic_started(&[zoom()], &policy, start);
        let fired = start + policy.threshold;
        assert_eq!(detection.due(fired, &policy, || false), vec![zoom()]);
        detection.mic_stopped(&[zoom()]);
        detection.mic_started(&[zoom()], &policy, fired);
        assert_eq!(detection.next_deadline(), None);
        detection.mic_stopped(&[zoom()]);
        detection.forget_cooldowns();
        detection.mic_started(&[zoom()], &policy, fired);
        assert_eq!(detection.next_deadline(), Some(fired + policy.threshold));
    }
}
