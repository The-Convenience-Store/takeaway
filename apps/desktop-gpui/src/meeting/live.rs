//! The live meeting as the note, its transcript and the floating bar see it, reduced to what
//! they render.

use desktop_runtime::SessionId;
use gpui::{App, AppContext, Context, Entity, Global, SharedString};

use super::capture::{CaptureService, CaptureUpdate, Health, Phase};

/// The mode of one session. Starting a capture stays `Inactive` until the
/// recorder reports it active.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SessionMode {
    #[default]
    Inactive,
    Active,
    Finalizing,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LiveMeeting {
    pub session: SessionId,
    pub mode: SessionMode,
    /// `hypot(mic, speaker)` of the 0–1 channel levels, capped at 1.
    pub amplitude: f32,
    /// A capture-health warning such as "Microphone unavailable".
    pub warning: Option<SharedString>,
}

impl LiveMeeting {
    pub fn new(session: SessionId, mode: SessionMode) -> Self {
        Self {
            session,
            mode,
            amplitude: 0.,
            warning: None,
        }
    }

    pub fn live(&self) -> bool {
        matches!(self.mode, SessionMode::Active | SessionMode::Finalizing)
    }
}

#[derive(Default)]
pub struct LiveState {
    current: Option<LiveMeeting>,
    revision: u64,
}

struct LiveGlobal(Entity<LiveState>);
impl Global for LiveGlobal {}

impl LiveState {
    pub fn install(cx: &mut App) -> Entity<Self> {
        let state = cx.new(|_| Self::default());
        cx.set_global(LiveGlobal(state.clone()));
        state
    }

    pub fn global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<LiveGlobal>().map(|global| global.0.clone())
    }

    pub fn current(&self) -> Option<&LiveMeeting> {
        self.current.as_ref()
    }

    pub fn session(&self, session: &SessionId) -> Option<&LiveMeeting> {
        self.current
            .as_ref()
            .filter(|live| &live.session == session)
    }

    /// The session's mode, `Inactive` when nothing is live or the state is not installed.
    pub fn mode(cx: &App, session: &SessionId) -> SessionMode {
        Self::global(cx)
            .and_then(|state| state.read(cx).session(session).map(|live| live.mode))
            .unwrap_or_default()
    }

    /// Replaces the live meeting outright; the capture poll uses `sync` instead.
    pub fn set(&mut self, live: Option<LiveMeeting>, cx: &mut Context<Self>) {
        self.current = live;
        cx.notify();
    }

    /// Folds the capture's latest state in, notifying observers only when something changed.
    pub fn sync(&mut self, capture: &CaptureService, cx: &mut Context<Self>) {
        let update = capture.take_update(self.revision);
        self.revision = update.revision;
        let next = self.apply(update);
        if next != self.current {
            self.current = next;
            cx.notify();
        }
    }

    fn apply(&mut self, update: CaptureUpdate) -> Option<LiveMeeting> {
        let mode = match update.phase {
            Phase::Listening => SessionMode::Active,
            Phase::Finalizing => SessionMode::Finalizing,
            Phase::Idle | Phase::Loading | Phase::Failed => SessionMode::Inactive,
        };
        let session = update.session.filter(|_| mode != SessionMode::Inactive);
        let session = session?;
        let (mic, speaker) = update.amplitude;
        let level = |value: u16| (f32::from(value) / 1000.).clamp(0., 1.);
        Some(LiveMeeting {
            session,
            mode,
            amplitude: level(mic).hypot(level(speaker)).min(1.),
            warning: capture_warning(&update.health, update.audio_interrupted).map(Into::into),
        })
    }
}

/// The warning for the capture's health, if any.
pub fn capture_warning(health: &Health, interrupted: bool) -> Option<&'static str> {
    let warning =
        if health.unavailable || (health.mic == Some(false) && health.speaker == Some(false)) {
            "No audio is being captured"
        } else if health.mic == Some(false) {
            if health.speaker == Some(true) {
                "Microphone unavailable. System audio continues"
            } else {
                "Microphone unavailable"
            }
        } else if health.speaker == Some(false) {
            if health.mic == Some(true) {
                "System audio unavailable. Microphone capture continues"
            } else {
                "System audio unavailable"
            }
        } else if interrupted {
            "Audio capture was interrupted"
        } else {
            return None;
        };
    Some(warning)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn update(phase: Phase) -> CaptureUpdate {
        CaptureUpdate {
            session: Some(SessionId("s".into())),
            phase,
            status: "".into(),
            error: None,
            amplitude: (0, 0),
            changes: Default::default(),
            revision: 1,
            resync: false,
            health: Health::default(),
            audio_interrupted: false,
            requested_live: Some(false),
            live_active: Some(false),
            degraded: None,
            stalled: false,
            provider: "takeaway".into(),
        }
    }

    #[test]
    fn capture_updates_follow_session_modes_and_warnings() {
        let mut state = LiveState::default();
        assert_eq!(state.apply(update(Phase::Loading)), None);

        let mut listening = update(Phase::Listening);
        listening.amplitude = (600, 800);
        listening.health = Health {
            mic: Some(false),
            speaker: Some(true),
            unavailable: false,
        };
        let live = state.apply(listening).unwrap();
        assert_eq!(live.mode, SessionMode::Active);
        assert!((live.amplitude - 1.).abs() < 1e-6);
        assert_eq!(
            live.warning.as_deref(),
            Some("Microphone unavailable. System audio continues")
        );

        let finalizing = state.apply(update(Phase::Finalizing)).unwrap();
        assert_eq!(finalizing.mode, SessionMode::Finalizing);
        assert_eq!(finalizing.warning, None);
        assert_eq!(state.apply(update(Phase::Idle)), None);
    }
}
