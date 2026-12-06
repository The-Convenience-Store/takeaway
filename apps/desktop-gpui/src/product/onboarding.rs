//! First-run onboarding: the step order, which
//! sections show, and the decisions each step makes. `view` renders it.

mod view;

pub use view::{OnboardingPreview, OnboardingView, State};

/// `app_settings` key; a fresh profile has no row and needs onboarding.
pub const NEEDED_KEY: &str = "onboarding_needed";

pub fn needed(stored: Option<&serde_json::Value>) -> bool {
    stored.and_then(serde_json::Value::as_bool).unwrap_or(true)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Permissions,
    Login,
    Calendar,
    Final,
}

/// The steps in order; only macOS asks for permissions up front.
pub fn steps(macos: bool) -> &'static [Step] {
    const MACOS: &[Step] = &[Step::Permissions, Step::Login, Step::Calendar, Step::Final];
    if macos { MACOS } else { &MACOS[1..] }
}

pub fn next(steps: &[Step], step: Step) -> Option<Step> {
    let index = steps.iter().position(|candidate| *candidate == step)?;
    steps.get(index + 1).copied()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    Completed,
    Active,
    Upcoming,
}

/// A step's section relative to the current step; `None` for a step this platform does not have.
pub fn section(steps: &[Step], step: Step, current: Step) -> Option<Section> {
    let index = steps.iter().position(|candidate| *candidate == step)?;
    let current = steps.iter().position(|candidate| *candidate == current)?;
    Some(match index.cmp(&current) {
        std::cmp::Ordering::Less => Section::Completed,
        std::cmp::Ordering::Equal => Section::Active,
        std::cmp::Ordering::Greater => Section::Upcoming,
    })
}

/// A permission's grant state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Access {
    #[default]
    NeverRequested,
    Denied,
    Authorized,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Permission {
    Microphone,
    SystemAudio,
    Accessibility,
    Calendar,
}

impl Permission {
    /// Row and target ids of the product permission service.
    pub fn id(self) -> &'static str {
        match self {
            Self::Microphone => "microphone",
            Self::SystemAudio => "system_audio",
            Self::Accessibility => "accessibility",
            Self::Calendar => "calendar",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PermissionAction {
    Request,
    OpenSettings,
}

/// What a permission's button does. On macOS a denied microphone or system-audio grant can
/// only be changed in System Settings; elsewhere the runtime retries the request.
pub fn permission_action(permission: Permission, access: Access, macos: bool) -> PermissionAction {
    let opens_settings_when_denied = macos && permission != Permission::Accessibility;
    if opens_settings_when_denied && access == Access::Denied {
        PermissionAction::OpenSettings
    } else {
        PermissionAction::Request
    }
}

/// The permissions step continues by itself once every listed grant is authorized.
pub fn permissions_complete(
    microphone: Access,
    system_audio: Access,
    accessibility: Access,
) -> bool {
    [microphone, system_audio, accessibility]
        .iter()
        .all(|access| *access == Access::Authorized)
}

/// What the account step shows about the signed-in account's plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrialPhase {
    AlreadyPaid,
    Started {
        days: Option<u32>,
    },
    /// No plan and the trial was used: checkout instead, and the step waits.
    Checkout,
    NotEligible,
}

impl TrialPhase {
    /// How long the result stays on screen before the step continues, if it does by itself.
    pub fn continue_after_ms(&self) -> Option<u64> {
        match self {
            Self::Started { .. } => Some(2500),
            Self::AlreadyPaid => Some(1500),
            Self::Checkout => None,
            Self::NotEligible => Some(0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_profiles_need_onboarding_until_it_is_finished() {
        assert!(needed(None));
        assert!(needed(Some(&serde_json::json!(true))));
        assert!(!needed(Some(&serde_json::json!(false))));
    }

    #[test]
    fn only_macos_asks_for_permissions_and_later_steps_stay_hidden() {
        assert_eq!(steps(true)[0], Step::Permissions);
        assert_eq!(steps(false)[0], Step::Login);
        assert_eq!(section(steps(false), Step::Permissions, Step::Login), None);
        assert_eq!(next(steps(true), Step::Final), None);
        // Imports moved out of onboarding into Settings, so the calendar leads to the end.
        assert_eq!(next(steps(true), Step::Calendar), Some(Step::Final));
        let steps = steps(true);
        assert_eq!(
            section(steps, Step::Permissions, Step::Calendar),
            Some(Section::Completed)
        );
        assert_eq!(
            section(steps, Step::Final, Step::Calendar),
            Some(Section::Upcoming)
        );
    }

    #[test]
    fn denied_macos_audio_opens_settings_but_first_requests_prompt() {
        assert_eq!(
            permission_action(Permission::Microphone, Access::NeverRequested, true),
            PermissionAction::Request
        );
        assert_eq!(
            permission_action(Permission::SystemAudio, Access::Denied, true),
            PermissionAction::OpenSettings
        );
        assert_eq!(
            permission_action(Permission::Accessibility, Access::Denied, true),
            PermissionAction::Request
        );
        assert_eq!(
            permission_action(Permission::Microphone, Access::Denied, false),
            PermissionAction::Request
        );
    }

    #[test]
    fn permissions_continue_only_when_every_grant_is_authorized() {
        use Access::*;
        assert!(permissions_complete(Authorized, Authorized, Authorized));
        assert!(!permissions_complete(Authorized, Denied, Authorized));
        assert!(!permissions_complete(
            Authorized,
            Authorized,
            NeverRequested
        ));
    }
}
