//! Apple Reminders: where an action item goes when its Send to Reminders button is pressed.

use std::sync::Arc;

use gpui::{App, Global};

/// The `app_settings` switch that shows the button.
pub const SETTING: &str = "todo_apple_reminders";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SendError {
    /// Reminders access is off for the app in System Settings.
    Denied,
    /// Reminders has no default list to add to.
    NoList,
    Failed,
}

pub trait Reminders: Send + Sync {
    /// Adds a reminder to the default list, asking for access the first time.
    fn send(&self, title: &str, notes: &str) -> Result<(), SendError>;
}

/// Replaces the system Reminders (tests and screenshots).
#[derive(Clone)]
pub struct RemindersOverride(pub Arc<dyn Reminders>);

impl Global for RemindersOverride {}

pub fn reminders(cx: &App) -> Arc<dyn Reminders> {
    cx.try_global::<RemindersOverride>()
        .map(|installed| installed.0.clone())
        .unwrap_or_else(|| Arc::new(SystemReminders))
}

struct SystemReminders;

impl Reminders for SystemReminders {
    #[cfg(target_os = "macos")]
    fn send(&self, title: &str, notes: &str) -> Result<(), SendError> {
        use takeaway_apple_calendar::{CalendarAuthStatus, Error, Handle};
        if Handle::reminders_authorization_status() == CalendarAuthStatus::NotDetermined {
            Handle::request_reminders_access();
        }
        Handle::create_reminder(title, notes).map_err(|error| match error {
            Error::PermissionDenied(_) => SendError::Denied,
            Error::CalendarNotFound => SendError::NoList,
            error => {
                tracing::warn!(%error, "reminder not saved");
                SendError::Failed
            }
        })
    }

    #[cfg(not(target_os = "macos"))]
    fn send(&self, _: &str, _: &str) -> Result<(), SendError> {
        Err(SendError::Denied)
    }
}
