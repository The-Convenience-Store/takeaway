//! Chooses the audio engine once per capture and keeps it. The native engine records every
//! two-track capture of the Mac's current default input when its helper is installed; the in-process
//! engine keeps a named microphone, partial captures and platforms or builds without the helper.
//! A native failure is an error, never a quiet in-process fallback, and a re-open asks for exactly the
//! scope the capture already had.

use std::collections::HashMap;
use std::sync::{
    Arc, Mutex, MutexGuard, Weak,
    atomic::{AtomicBool, Ordering},
};

use futures_util::future::BoxFuture;
use futures_util::{FutureExt, StreamExt};
use takeaway_audio::meeting::{
    CaptureEndReason, CaptureEngine, CaptureIdentity, CaptureInstant, CaptureProvenance,
    CaptureScope, EngineAvailability, MeetingCaptureControl, MeetingCaptureEngine,
    MeetingCaptureEvent, MeetingCaptureRequest, MeetingEventStream, ScopeRequest,
};
use takeaway_audio::{
    AudioProvider, CaptureConfig, CaptureEvent, CaptureFrame, CaptureStream, Error,
};

use super::{MeetingRuntime, staging};

/// Ended captures whose staging waits for adoption; older ones are left to the startup sweep.
const ROUTES_KEPT: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct MeetingCaptureCapability {
    pub availability: Option<EngineAvailability>,
    pub engine: CaptureEngine,
    pub reason: Option<String>,
}

struct Route {
    capture: CaptureIdentity,
    engine: CaptureEngine,
    scope: Option<CaptureScope>,
    controls: Vec<Arc<dyn MeetingCaptureControl>>,
    /// The newest helper did not take the pause it was opened under.
    pause_refused: Arc<AtomicBool>,
    /// Shared by every in-process stream of this capture, including a device-driven reopen.
    in_process_paused: Arc<AtomicBool>,
    order: u64,
}

type HelperEndHandler = Arc<dyn Fn(&CaptureIdentity, CaptureEndReason) + Send + Sync>;

pub struct MeetingAudioRouter {
    inner: Arc<dyn AudioProvider>,
    runtime: Arc<MeetingRuntime>,
    routes: Mutex<(u64, HashMap<String, Route>)>,
    helper_end: Mutex<Option<HelperEndHandler>>,
    this: Weak<MeetingAudioRouter>,
}

impl MeetingAudioRouter {
    pub fn new(inner: Arc<dyn AudioProvider>, runtime: Arc<MeetingRuntime>) -> Arc<Self> {
        Arc::new_cyclic(|this| Self {
            inner,
            runtime,
            routes: Mutex::default(),
            helper_end: Mutex::default(),
            this: this.clone(),
        })
    }

    /// Called when the native helper itself ended a capture (the call's app quit, the maximum
    /// length was reached). The capture has already finished with that reason; the handler stops
    /// the recorder through the record path, since a reopen would only record nothing or exceed
    /// the limit.
    pub fn on_helper_end(
        &self,
        handler: impl Fn(&CaptureIdentity, CaptureEndReason) + Send + Sync + 'static,
    ) {
        *self
            .helper_end
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(Arc::new(handler));
    }

    /// [`MeetingRuntime::set_account`], then stops the ended capture's native helper. The caller
    /// stops the recorder.
    pub fn set_account(&self, account_id: Option<String>) -> Option<CaptureIdentity> {
        let ended = self.runtime.set_account(account_id)?;
        self.stop_helpers(&ended);
        Some(ended)
    }

    /// True while this current capture has an open native helper or in-process stream.
    pub fn can_pause(&self, capture: &CaptureIdentity) -> bool {
        self.current_control(capture).is_some()
    }

    /// Pauses the capture and resolves on the native helper's acknowledgement; an in-process
    /// capture switches to clock-padding gaps immediately. Stale or finished captures are refused.
    pub fn pause(&self, capture: &CaptureIdentity) -> BoxFuture<'static, Result<(), Error>> {
        self.toggle(capture, true)
    }

    pub fn resume(&self, capture: &CaptureIdentity) -> BoxFuture<'static, Result<(), Error>> {
        self.toggle(capture, false)
    }

    fn current_control(&self, capture: &CaptureIdentity) -> Option<PauseControl> {
        use takeaway_audio::meeting::CaptureAuthority;

        if !self.runtime.is_current(capture) {
            return None;
        }
        let routes = self.routes();
        let route = routes.1.get(&capture.capture_id)?;
        match route.engine {
            CaptureEngine::Helper => route
                .controls
                .last()
                .map(|control| PauseControl::Helper(control.clone(), route.pause_refused.clone())),
            CaptureEngine::InProcess => {
                Some(PauseControl::InProcess(route.in_process_paused.clone()))
            }
        }
    }

    fn toggle(
        &self,
        capture: &CaptureIdentity,
        paused: bool,
    ) -> BoxFuture<'static, Result<(), Error>> {
        let control = self.current_control(capture);
        let already = self
            .runtime
            .active()
            .is_some_and(|active| active.identity == *capture && active.paused == paused);
        let runtime = self.runtime.clone();
        let capture = capture.clone();
        async move {
            let Some(control) = control else {
                return Err(Error::MeetingCaptureUnavailable(
                    "this recording can't pause".into(),
                ));
            };
            if already {
                return Ok(());
            }
            match (control, paused) {
                (PauseControl::Helper(control, _), true) => control.pause().await?,
                (PauseControl::Helper(control, refused), false) => {
                    // A helper that never paused refuses to resume; the recording still must.
                    if let Err(error) = control.resume().await
                        && !refused.load(Ordering::Acquire)
                    {
                        return Err(error);
                    }
                }
                (PauseControl::InProcess(flag), paused) => flag.store(paused, Ordering::Release),
            }
            runtime
                .set_paused(&capture, paused)
                .map_err(|error| Error::MeetingCaptureFailed(error.to_string()))
        }
        .boxed()
    }

    pub fn runtime(&self) -> &Arc<MeetingRuntime> {
        &self.runtime
    }

    pub fn capability(&self, mic_device: Option<&str>) -> MeetingCaptureCapability {
        let availability = self
            .inner
            .meeting_engine()
            .map(|engine| engine.availability());
        // Match the source actor's Bluetooth replacement before predicting which engine opens.
        let mic_device = takeaway_listener_core::actors::active_mic_device(
            mic_device
                .filter(|device| !device.is_empty())
                .map(str::to_owned),
            self.inner.as_ref(),
        );
        let (engine, reason) = self.choose(mic_device.as_deref());
        MeetingCaptureCapability {
            availability,
            engine,
            reason,
        }
    }

    fn choose(&self, mic_device: Option<&str>) -> (CaptureEngine, Option<String>) {
        let Some(engine) = self.inner.meeting_engine() else {
            return (
                CaptureEngine::InProcess,
                Some("no native meeting engine on this platform".into()),
            );
        };
        match engine.availability() {
            EngineAvailability::Unavailable { reason } => (CaptureEngine::InProcess, Some(reason)),
            EngineAvailability::Available { selects_microphone } => {
                // A named microphone stays that device for the whole recording, even when it is
                // the default now: an engine that only records the default input follows the Mac
                // to whatever input becomes the default mid-recording.
                let named = mic_device.is_some_and(|device| !device.is_empty());
                if named && !selects_microphone {
                    (
                        CaptureEngine::InProcess,
                        Some("the selected microphone needs the existing engine".into()),
                    )
                } else {
                    (CaptureEngine::Helper, None)
                }
            }
        }
    }

    fn routes(&self) -> MutexGuard<'_, (u64, HashMap<String, Route>)> {
        self.routes
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// The engine this capture uses, decided at its first open and fixed afterwards.
    fn route_for(
        &self,
        capture: &CaptureIdentity,
        mic_device: Option<&str>,
        partial: bool,
    ) -> (CaptureEngine, Option<CaptureScope>) {
        let mut routes = self.routes();
        let (counter, routes) = &mut *routes;
        if let Some(route) = routes.get(&capture.capture_id) {
            return (route.engine, route.scope.clone());
        }
        let (engine, reason) = if partial {
            // The native engine records both tracks; single-track opens (onboarding) stay in process.
            (CaptureEngine::InProcess, None)
        } else {
            self.choose(mic_device)
        };
        if let Some(reason) = reason {
            tracing::info!(%reason, "meeting_capture_using_in_process_engine");
        }
        *counter += 1;
        routes.insert(
            capture.capture_id.clone(),
            Route {
                capture: capture.clone(),
                engine,
                scope: None,
                controls: Vec::new(),
                pause_refused: Arc::default(),
                in_process_paused: Arc::new(AtomicBool::new(false)),
                order: *counter,
            },
        );
        (engine, None)
    }

    fn open_native(
        &self,
        capture: CaptureIdentity,
        previous: Option<CaptureScope>,
        config: CaptureConfig,
    ) -> Result<CaptureStream, Error> {
        let engine = self.inner.meeting_engine().ok_or_else(|| {
            Error::MeetingCaptureUnavailable("the native engine went away".into())
        })?;
        let staging_dir = self
            .runtime
            .staging_dir(&capture)
            .map_err(|error| Error::MeetingCaptureFailed(error.to_string()))?;
        let scope = previous
            .clone()
            .map_or(ScopeRequest::Discover, ScopeRequest::Exactly);
        // Each helper counts frames from its own start. A reopened helper's instants are shifted
        // to where it joined this capture's timeline.
        let base = match previous {
            Some(_) => self
                .runtime
                .instant_from_wall_ms(&capture, super::now_ms())
                .unwrap_or(CaptureInstant(0)),
            None => CaptureInstant(0),
        };
        let opened = engine.open(MeetingCaptureRequest {
            capture: capture.clone(),
            scope,
            staging_dir,
            config,
            locale: None,
        })?;
        // The control is routed before `confirm` announces the start, so an observer of `Started`
        // already sees a pausable capture.
        if let Some(route) = self.routes().1.get_mut(&capture.capture_id) {
            route.controls.push(opened.control.clone());
        }
        let confirmed = match &previous {
            Some(expected) if *expected != opened.scope => Err(Error::MeetingCaptureFailed(
                "the engine opened a different scope".into(),
            )),
            _ => self
                .runtime
                .confirm(&capture, opened.scope.clone(), opened.provenance)
                .map_err(|error| Error::MeetingCaptureFailed(error.to_string())),
        };
        if let Err(error) = confirmed {
            if let Some(route) = self.routes().1.get_mut(&capture.capture_id) {
                route
                    .controls
                    .retain(|control| !Arc::ptr_eq(control, &opened.control));
            }
            spawn_stop(opened.control);
            return Err(error);
        }
        if let Some(route) = self.routes().1.get_mut(&capture.capture_id) {
            route.scope = Some(opened.scope.clone());
        }
        // A new helper starts recording: one replacing a paused capture's helper pauses again,
        // and nothing it hears is kept until the user resumes.
        let mut stream = opened.stream;
        if self
            .runtime
            .active()
            .is_some_and(|active| active.identity == capture && active.paused)
        {
            let refused = self
                .routes()
                .1
                .get_mut(&capture.capture_id)
                .map(|route| {
                    route.pause_refused = Arc::default();
                    route.pause_refused.clone()
                })
                .unwrap_or_default();
            spawn_pause(opened.control.clone(), refused);
            stream = silent_until_resumed(stream, self.runtime.clone(), capture.clone());
        }
        forward_events(self.this.clone(), capture, base, opened.events);
        Ok(stream)
    }

    fn open_in_process(
        &self,
        capture: &CaptureIdentity,
        sample_rate: u32,
        open: impl FnOnce() -> Result<CaptureStream, Error>,
    ) -> Result<CaptureStream, Error> {
        let stream = open()?;
        let paused = self
            .routes()
            .1
            .get(&capture.capture_id)
            .map(|route| route.in_process_paused.clone())
            .unwrap_or_default();
        // The pause belongs to the capture, not to one device stream. A reopened stream therefore
        // starts in the same state and shares later toggles with the router.
        if self
            .runtime
            .active()
            .is_some_and(|active| active.identity == *capture && active.paused)
        {
            paused.store(true, Ordering::Release);
        }
        let stream = stream.map_events(move |event| match event {
            CaptureEvent::Frame(frame) if paused.load(Ordering::Acquire) => {
                CaptureEvent::Gap(silent_frame(&frame))
            }
            event => event,
        });
        self.runtime
            .confirm(
                capture,
                CaptureScope::System,
                CaptureProvenance::in_process(sample_rate),
            )
            .map_err(|error| Error::MeetingCaptureFailed(error.to_string()))?;
        Ok(stream)
    }

    /// Ends the capture in the runtime and asks its native helper to finish its tracks.
    pub fn finish_capture(&self, capture: &CaptureIdentity, reason: CaptureEndReason) {
        self.runtime.finish(capture, reason);
        self.stop_helpers(capture);
    }

    fn stop_helpers(&self, capture: &CaptureIdentity) {
        let controls = self
            .routes()
            .1
            .get(&capture.capture_id)
            .map(|route| route.controls.clone())
            .unwrap_or_default();
        for control in controls {
            spawn_stop(control);
        }
        self.trim_routes();
    }

    fn helper_ended(&self, capture: &CaptureIdentity, reason: CaptureEndReason) {
        use takeaway_audio::meeting::CaptureAuthority;

        if !self.runtime.is_current(capture) {
            return;
        }
        self.finish_capture(capture, reason);
        let handler = self
            .helper_end
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        match handler {
            Some(handler) => handler(capture, reason),
            None => tracing::warn!(?reason, "native_meeting_helper_end_without_handler"),
        }
    }

    /// Takeaway durably saved this session's audio: ended captures may drop their raw staging.
    pub fn adopt(&self, session_id: &str) -> usize {
        let adopted: Vec<Route> = {
            let mut routes = self.routes();
            let ids: Vec<String> = routes
                .1
                .values()
                .filter(|route| {
                    route.capture.session_id == session_id
                        && self.runtime.active_for_session(session_id).as_ref()
                            != Some(&route.capture)
                })
                .map(|route| route.capture.capture_id.clone())
                .collect();
            ids.iter().filter_map(|id| routes.1.remove(id)).collect()
        };
        for route in &adopted {
            for control in &route.controls {
                if let Err(error) = control.release_staging() {
                    tracing::warn!(%error, "native_meeting_staging_release_failed");
                }
            }
            if let Err(error) =
                staging::remove_staging(self.runtime.staging_root(), &route.capture.capture_id)
            {
                tracing::warn!(%error, "native_meeting_staging_remove_failed");
            }
        }
        self.sweep_staging();
        adopted.len()
    }

    /// Removes raw staging no route still owns: what a crash, force quit or discarded recording
    /// left behind. Active captures and ended ones awaiting adoption keep theirs.
    pub fn sweep_staging(&self) -> Vec<String> {
        // Read before the routes: a capture that starts while the sweep runs was created after
        // this, so it is left alone even though the snapshot below doesn't know it.
        let started = super::now_ms();
        let routed: std::collections::HashSet<String> = self.routes().1.keys().cloned().collect();
        let active = self
            .runtime
            .active()
            .map(|active| active.identity.capture_id);
        let removed = staging::sweep_staging(
            self.runtime.staging_root(),
            active.as_deref(),
            |staged| staged.created_at_ms < started && !routed.contains(&staged.capture.capture_id),
            staging::STAGING_MAX_AGE,
        );
        match removed {
            Ok(removed) => removed,
            Err(error) => {
                tracing::warn!(%error, "native_meeting_staging_sweep_failed");
                Vec::new()
            }
        }
    }

    fn trim_routes(&self) {
        let active = self
            .runtime
            .active()
            .map(|active| active.identity.capture_id);
        let mut routes = self.routes();
        while routes.1.len() > ROUTES_KEPT {
            let Some(oldest) = routes
                .1
                .values()
                .filter(|route| Some(&route.capture.capture_id) != active.as_ref())
                .min_by_key(|route| route.order)
                .map(|route| route.capture.capture_id.clone())
            else {
                break;
            };
            routes.1.remove(&oldest);
        }
    }

    pub fn engine_of(&self, capture: &CaptureIdentity) -> Option<CaptureEngine> {
        self.routes()
            .1
            .get(&capture.capture_id)
            .map(|route| route.engine)
    }
}

enum PauseControl {
    Helper(Arc<dyn MeetingCaptureControl>, Arc<AtomicBool>),
    InProcess(Arc<AtomicBool>),
}

/// A pause discards device audio but keeps its duration in the recording, exactly like the native
/// helper's clock padding. Transcript offsets and the saved audio therefore stay aligned.
fn silent_frame(frame: &CaptureFrame) -> CaptureFrame {
    let silence = |samples: &Arc<[f32]>| Arc::<[f32]>::from(vec![0.0; samples.len()]);
    CaptureFrame {
        raw_mic: silence(&frame.raw_mic),
        raw_speaker: silence(&frame.raw_speaker),
        aec_mic: frame.aec_mic.as_ref().map(silence),
    }
}

/// Replaces a helper's audio with silence while its capture is paused, whether or not the helper
/// took the pause. A capture that ended while paused stays silent.
fn silent_until_resumed(
    stream: CaptureStream,
    runtime: Arc<MeetingRuntime>,
    capture: CaptureIdentity,
) -> CaptureStream {
    let mut silent = true;
    stream.map_events(move |event| match event {
        CaptureEvent::Frame(frame) if silent => {
            silent = !runtime
                .active()
                .is_some_and(|active| active.identity == capture && !active.paused);
            if silent {
                CaptureEvent::Gap(silent_frame(&frame))
            } else {
                CaptureEvent::Frame(frame)
            }
        }
        event => event,
    })
}

fn spawn_stop(control: Arc<dyn MeetingCaptureControl>) {
    let stop = control.stop();
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => {
            handle.spawn(async move {
                if let Err(error) = stop.await {
                    tracing::warn!(%error, "native_meeting_capture_stop_failed");
                }
            });
        }
        Err(_) => tracing::warn!("native_meeting_capture_stop_without_runtime"),
    }
}

fn spawn_pause(control: Arc<dyn MeetingCaptureControl>, refused: Arc<AtomicBool>) {
    let pause = control.pause();
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => {
            handle.spawn(async move {
                if let Err(error) = pause.await {
                    refused.store(true, Ordering::Release);
                    tracing::warn!(%error, "native_meeting_capture_repause_failed");
                }
            });
        }
        Err(_) => tracing::warn!("native_meeting_capture_repause_without_runtime"),
    }
}

fn rebase(event: MeetingCaptureEvent, base: CaptureInstant) -> MeetingCaptureEvent {
    use MeetingCaptureEvent::*;

    let shift = |at: CaptureInstant| CaptureInstant(at.0.saturating_add(base.0));
    match event {
        Observation(mut observation) => {
            observation.at = shift(observation.at);
            Observation(observation)
        }
        ObservationUnavailable { at, reason } => ObservationUnavailable {
            at: shift(at),
            reason,
        },
        Paused { at } => Paused { at: shift(at) },
        Resumed { at } => Resumed { at: shift(at) },
        MicProcessingChanged { at, mic } => MicProcessingChanged { at: shift(at), mic },
        Ended { at, reason } => Ended {
            at: shift(at),
            reason,
        },
        event @ TrackStatus { .. } => event,
    }
}

fn forward_events(
    router: Weak<MeetingAudioRouter>,
    capture: CaptureIdentity,
    base: CaptureInstant,
    mut events: MeetingEventStream,
) {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        tracing::warn!("native_meeting_events_without_runtime");
        return;
    };
    handle.spawn(async move {
        while let Some(event) = events.next().await {
            let event = rebase(event, base);
            let Some(owner) = router.upgrade() else {
                return;
            };
            let runtime = &owner.runtime;
            if !matches!(event, MeetingCaptureEvent::Observation(_))
                && let Err(error) = runtime.record_helper_event(&capture, &event)
            {
                tracing::debug!(%error, "native_meeting_evidence_dropped");
            }
            let result = match event {
                MeetingCaptureEvent::Observation(observation) if observation.capture == capture => {
                    runtime.observe(observation)
                }
                MeetingCaptureEvent::Observation(_) => {
                    tracing::warn!("native_meeting_observation_for_other_capture");
                    Ok(())
                }
                MeetingCaptureEvent::Paused { .. } => runtime.set_paused(&capture, true),
                MeetingCaptureEvent::Resumed { .. } => runtime.set_paused(&capture, false),
                MeetingCaptureEvent::MicProcessingChanged { mic, .. } => {
                    tracing::info!(?mic, "native_meeting_mic_processing_changed");
                    runtime.set_mic_processing(&capture, mic)
                }
                MeetingCaptureEvent::TrackStatus { track, status } => {
                    tracing::info!(?track, ?status, "native_meeting_track_status");
                    Ok(())
                }
                MeetingCaptureEvent::ObservationUnavailable { reason, .. } => {
                    tracing::debug!(%reason, "native_meeting_observation_unavailable");
                    Ok(())
                }
                MeetingCaptureEvent::Ended { reason, .. } => {
                    tracing::info!(?reason, "native_meeting_helper_ended");
                    if matches!(
                        reason,
                        CaptureEndReason::AppClosed | CaptureEndReason::DurationLimit
                    ) {
                        owner.helper_ended(&capture, reason);
                    }
                    Ok(())
                }
            };
            if let Err(error) = result {
                tracing::debug!(%error, "native_meeting_event_dropped");
            }
        }
    });
}

impl AudioProvider for MeetingAudioRouter {
    fn open_capture(&self, config: CaptureConfig) -> Result<CaptureStream, Error> {
        let active = self
            .runtime
            .active()
            .ok_or_else(|| Error::MeetingCaptureFailed("the recording has already ended".into()))?;
        let capture = active.identity;
        match self.route_for(&capture, config.mic_device.as_deref(), false) {
            (CaptureEngine::Helper, previous) => self.open_native(capture, previous, config),
            (CaptureEngine::InProcess, _) => {
                let sample_rate = config.sample_rate;
                self.open_in_process(&capture, sample_rate, || self.inner.open_capture(config))
            }
        }
    }

    fn open_speaker_capture(
        &self,
        sample_rate: u32,
        chunk_size: usize,
    ) -> Result<CaptureStream, Error> {
        let active = self
            .runtime
            .active()
            .ok_or_else(|| Error::MeetingCaptureFailed("the recording has already ended".into()))?;
        match self.route_for(&active.identity, None, true) {
            (CaptureEngine::Helper, _) => Err(Error::MeetingCaptureUnavailable(
                "the native engine records both tracks".into(),
            )),
            (CaptureEngine::InProcess, _) => {
                self.open_in_process(&active.identity, sample_rate, || {
                    self.inner.open_speaker_capture(sample_rate, chunk_size)
                })
            }
        }
    }

    fn open_mic_capture(
        &self,
        device: Option<String>,
        sample_rate: u32,
        chunk_size: usize,
    ) -> Result<CaptureStream, Error> {
        let active = self
            .runtime
            .active()
            .ok_or_else(|| Error::MeetingCaptureFailed("the recording has already ended".into()))?;
        match self.route_for(&active.identity, device.as_deref(), true) {
            (CaptureEngine::Helper, _) => Err(Error::MeetingCaptureUnavailable(
                "the native engine records both tracks".into(),
            )),
            (CaptureEngine::InProcess, _) => {
                self.open_in_process(&active.identity, sample_rate, || {
                    self.inner.open_mic_capture(device, sample_rate, chunk_size)
                })
            }
        }
    }

    fn default_device_name(&self) -> String {
        self.inner.default_device_name()
    }

    fn list_mic_devices(&self) -> Vec<String> {
        self.inner.list_mic_devices()
    }

    fn play_silence(&self) -> std::sync::mpsc::Sender<()> {
        self.inner.play_silence()
    }

    fn play_bytes(&self, bytes: &'static [u8]) -> std::sync::mpsc::Sender<()> {
        self.inner.play_bytes(bytes)
    }

    fn probe_mic(&self, device: Option<String>) -> Result<(), Error> {
        self.inner.probe_mic(device)
    }

    fn probe_speaker(&self) -> Result<(), Error> {
        self.inner.probe_speaker()
    }

    fn meeting_engine(&self) -> Option<Arc<dyn MeetingCaptureEngine>> {
        self.inner.meeting_engine()
    }
}
