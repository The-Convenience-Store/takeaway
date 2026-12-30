/// One entry of the settings sidebar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Page {
    pub id: &'static str,
    pub group: &'static str,
    pub label: &'static str,
    pub icon: &'static str,
    /// Labels of the controls on the page, so search finds a page by what it contains.
    pub terms: &'static [&'static str],
}

const fn page_entry(
    id: &'static str,
    group: &'static str,
    label: &'static str,
    icon: &'static str,
    terms: &'static [&'static str],
) -> Page {
    Page {
        id,
        group,
        label,
        icon,
        terms,
    }
}

const PAGES: &[Page] = &[
    page_entry(
        "app",
        "App",
        "General",
        "product/Settings02Icon.svg",
        &[
            "Start Takeaway at login",
            "Automatically install updates",
            "Show app in Dock",
            "Show tray icon",
            "Show in menu bar",
            "Language & region",
            "Main language",
            "Additional spoken languages",
            "Timezone",
            "Week starts on",
            "Storage",
            "Export location",
        ],
    ),
    page_entry(
        "account",
        "App",
        "Account",
        "product/UserIcon.svg",
        &["Your info", "Sign out"],
    ),
    page_entry(
        "billing",
        "App",
        "Billing",
        "product/CreditCardIcon.svg",
        &[
            "Your plan",
            "Manage billing",
            "Choose a plan",
            "Change plan",
            "Refresh plan",
        ],
    ),
    page_entry(
        "insights",
        "App",
        "Insights",
        "product/ChartLineData01Icon.svg",
        &["Hours transcribed", "Daily conversations"],
    ),
    page_entry(
        "appearance",
        "App",
        "Appearance",
        "product/Sun01Icon.svg",
        &[
            "Theme",
            "Light",
            "Dark",
            "System",
            "Use 24-hour time",
            "App icon",
            "Notes list",
            "Folder",
        ],
    ),
    page_entry(
        "notifications",
        "App",
        "Notifications",
        "product/BellIcon.svg",
        &[
            "Disable all notifications",
            "Notes ready",
            "Event notifications",
            "Recording status prompts",
            "Completion sound",
            "Bounce app icon",
            "Microphone detection",
            "Detection delay",
            "Exclude apps from detection",
            "Respect Do-Not-Disturb mode",
        ],
    ),
    page_entry(
        "connections",
        "App",
        "Connections",
        "product/ExternalLinkIcon.svg",
        &["Slack", "Zapier"],
    ),
    page_entry(
        "transcription",
        "AI",
        "Transcription",
        "product/AudioWaveformIcon.svg",
        &[
            "Configure providers",
            "API key",
            "Use on-device",
            "On-device",
            "Use your own key",
            "Manage local models",
        ],
    ),
    page_entry(
        "dictation",
        "AI",
        "Dictation",
        "product/Mic01Icon.svg",
        &[
            "Enable dictation",
            "Microphone",
            "Hands-free dictation",
            "Click here, then press your dictation shortcut.",
            "Last dictation",
        ],
    ),
    page_entry(
        "intelligence",
        "AI",
        "Intelligence",
        "product/SparkleIcon.svg",
        &[
            "Configure providers",
            "API key",
            "Use on-device",
            "On-device",
            "Use your own key",
        ],
    ),
    page_entry(
        "dictionary",
        "AI",
        "Dictionary",
        "product/BookOpen01Icon.svg",
        &["Add a name, acronym, or product term"],
    ),
    page_entry(
        "meetings",
        "Workspace",
        "Meetings",
        "product/Video01Icon.svg",
        &[
            "Primary recording device",
            "Start when meeting begins",
            "Join scheduled meetings",
            "Stop when meeting ends",
            "Post recording disclosure in meeting chat",
            "Capture meeting chat in My notes",
            "Capture shared screens in My notes",
            "Show the recording bar",
            "Recording shortcut",
            "Microphone",
            "Audio file retention",
            "Choose how long recordings stay on this device.",
        ],
    ),
    page_entry(
        "folders",
        "Workspace",
        "Folders",
        "workspace/Folder01Icon.svg",
        &[],
    ),
    page_entry(
        "calendar",
        "Workspace",
        "Calendar",
        "workspace/Calendar03Icon.svg",
        &[],
    ),
    page_entry(
        "templates",
        "Workspace",
        "Templates",
        "workspace/FileTextIcon.svg",
        &[],
    ),
    page_entry(
        "todo",
        "Workspace",
        "Ticket",
        "product/CheckmarkCircle02Icon.svg",
        &["Apple Reminders", "Send action items to Reminders"],
    ),
    page_entry(
        "imports",
        "Data",
        "Imports",
        "product/Download01Icon.svg",
        &[],
    ),
    page_entry(
        "privacy",
        "Advanced",
        "Privacy",
        "product/ShieldCheckIcon.svg",
        &[
            "Lock app",
            "Send sanitized crash and error reports to help improve Takeaway.",
        ],
    ),
    page_entry(
        "permissions",
        "Advanced",
        "Permissions",
        "product/LockPasswordIcon.svg",
        &["Microphone", "System audio", "Accessibility", "Calendar"],
    ),
    page_entry(
        "developers",
        "Advanced",
        "Developers",
        "product/CodeIcon.svg",
        &[
            "CLI & MCP",
            "Takeaway CLI",
            "MCP server",
            "Agent skills",
            "Webhooks",
        ],
    ),
];

/// Pages that open a workspace view instead of a settings page.
pub fn opens_workspace(page: Page) -> bool {
    matches!(page.id, "folders" | "calendar" | "templates")
}

/// The pages this build shows.
pub fn pages() -> impl Iterator<Item = Page> {
    shown(cfg!(target_os = "macos"))
}

// Ticket holds only Apple Reminders, which exists on macOS alone.
fn shown(macos: bool) -> impl Iterator<Item = Page> {
    PAGES
        .iter()
        .copied()
        .filter(move |page| macos || page.id != "todo")
}

pub fn page(id: &str) -> Page {
    let id = match id {
        "data" => "imports",
        "personalization" => "dictionary",
        "audio" => "meetings",
        "stats" => "insights",
        id => id,
    };
    pages().find(|page| page.id == id).unwrap_or(PAGES[0])
}

/// Every whitespace-separated query term must appear in the English or localized
/// group, label, or search terms for `locale`.
pub fn matches(page: Page, query: &str, locale: &str) -> bool {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return true;
    }
    let locale = crate::i18n::resolve_display_locale(locale);
    let mut parts: Vec<&str> = Vec::with_capacity((2 + page.terms.len()) * 2);
    for &entry in [page.group, page.label].iter().chain(page.terms) {
        parts.push(entry);
        let translated = crate::i18n::t_static(locale, entry);
        if translated != entry {
            parts.push(translated);
        }
    }
    let text = parts.join(" ").to_lowercase();
    query.split_whitespace().all(|term| text.contains(term))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found_in(query: &str, locale: &str) -> Vec<&'static str> {
        PAGES
            .iter()
            .filter(|page| matches(**page, query, locale))
            .map(|page| page.id)
            .collect()
    }

    fn found(query: &str) -> Vec<&'static str> {
        found_in(query, crate::i18n::SOURCE_LOCALE)
    }

    #[test]
    fn aliases_resolve_to_their_settings_pages() {
        for (alias, canonical) in [
            ("data", "imports"),
            ("personalization", "dictionary"),
            ("audio", "meetings"),
            ("stats", "insights"),
        ] {
            assert_eq!(page(alias), page(canonical));
        }
        assert_eq!(page("unknown").id, "app");
    }

    #[test]
    fn search_finds_pages_by_the_controls_they_contain() {
        assert_eq!(found("dock"), ["app"]);
        assert_eq!(found(" 24-HOUR "), ["appearance"]);
        assert_eq!(found("api key"), ["transcription", "intelligence"]);
        assert_eq!(found("change plan"), ["billing"]);
        assert_eq!(found("refresh plan"), ["billing"]);
        assert_eq!(found("on-device"), ["transcription", "intelligence"]);
        assert_eq!(found("own key"), ["transcription", "intelligence"]);
        assert_eq!(found("advanced lock"), ["privacy"]);
        // Keywords are static and keyless builds hide the usage data switch.
        assert!(!found("usage data").contains(&"privacy"));
        assert_eq!(
            found("microphone"),
            ["notifications", "dictation", "meetings", "permissions"]
        );
        assert_eq!(found("reminders"), ["todo"]);
        // The GitHub section of the Ticket page is hidden.
        assert!(!found("github").contains(&"todo"));
        assert!(found("no such setting").is_empty());
        assert_eq!(found("").len(), PAGES.len());
    }

    #[test]
    fn ticket_is_listed_only_on_macos() {
        let listed = |macos| shown(macos).any(|page| page.id == "todo");
        assert!(listed(true));
        assert!(!listed(false));
        assert_eq!(shown(false).count() + 1, PAGES.len());
    }

    #[test]
    fn search_matches_english_terms_in_every_locale() {
        for locale in ["en", "ko", "ja"] {
            assert_eq!(found_in("Main language", locale), ["app"]);
            assert!(found_in("기본 언어", locale).is_empty());
        }
    }
}
