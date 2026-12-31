//! Renders the app's main screens to PNGs, without opening a window, for side-by-side
//! comparison. The seeded library is copied beside them for other renderers.
//!
//! TAKEAWAY_SCREENS_DIR=/tmp/screens cargo test --test screens
//!
//! Set TAKEAWAY_SCREENS_DARK=1 as well to render the Night theme.
//! Seed data is every `tests/screens/*.sql`, applied in name order.
//!
//! Without TAKEAWAY_SCREENS_DIR it does nothing. A plain `main`: macOS needs the main thread.

use std::{path::PathBuf, sync::Arc, time::Duration};

use desktop_gpui::{
    application::ApplicationView,
    chat::{ChatView, state::ChatEvent},
    meeting::{
        floating::{FloatingBar, container_size},
        live::{LiveMeeting, LiveState, SessionMode},
        upload::{Progress, Transcriber, TranscriberGlobal, Transcription, Warn},
    },
    ui::theme::UiFonts,
    workspace::{assets::Assets, navigation::Route},
    zoom::{self, Zoom},
};
use desktop_runtime::{CancellationToken, Profile, RuntimeHandle, ServiceError, SessionId};
use gpui::{
    AnyWindowHandle, AppContext, Focusable, HeadlessAppContext, Modifiers, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput, ScrollDelta, ScrollEvent,
    ScrollSource, TouchPhase, WindowHandle, point, px, size,
};

#[path = "screens/coming.rs"]
mod coming;
#[path = "screens/getting_started.rs"]
mod getting_started;
const WINDOW: (f32, f32) = (1080., 720.);

fn main() {
    let Some(out) = std::env::var_os("TAKEAWAY_SCREENS_DIR").map(PathBuf::from) else {
        return;
    };
    // Before anything can click: no system dialog, app launch, permission prompt or sound.
    desktop_gpui::platform::os::go_headless();
    if std::env::var_os("TAKEAWAY_SCREENS_DARK").is_some() {
        desktop_gpui::ui::theme::force_dark_for_captures();
    }
    std::fs::create_dir_all(&out).unwrap();
    let profile = tempfile::tempdir().unwrap();
    let (runtime, ready) = desktop_gpui::runtime_bridge::start(Profile {
        database: profile.path().join("library.sqlite"),
    })
    .unwrap();
    finish_onboarding(&runtime);

    let text_system = gpui_platform::current_platform(true).text_system();
    let mut cx = HeadlessAppContext::with_platform(
        text_system,
        Arc::new(Assets),
        gpui_platform::current_headless_renderer,
    );
    // The runtime answers from its own threads, so the dispatcher must wait for real I/O.
    cx.allow_parking();
    cx.update(UiFonts::init);
    cx.update(|cx| {
        cx.set_global(Zoom::load(profile.path().join("zoom.json")));
        desktop_gpui::i18n::set_locale("en", cx);
    });
    // Imports detection and GitHub answer from fixtures, never this Mac;
    // the upload file picker answers as cancelled and its Finder reveal does nothing.
    cx.update(|cx| {
        use desktop_gpui::{meeting::upload::FilesGlobal, product, workspace::task};
        cx.set_global(product::local::imports::InstalledAppsOverride(Arc::new(
            Apps(vec![]),
        )));
        cx.set_global(task::GithubOverride(Arc::new(Github)));
        cx.set_global(FilesGlobal(std::rc::Rc::new(NoFiles)));
    });
    let window = {
        let runtime = runtime.clone();
        let profile = profile.path().to_path_buf();
        cx.open_window(size(px(WINDOW.0), px(WINDOW.1)), move |window, cx| {
            cx.new(|cx| {
                ApplicationView::new(
                    runtime,
                    ready,
                    desktop_gpui::launch::Storage {
                        channel: None,
                        root: profile.clone(),
                        database_dir: profile.clone(),
                        pointer: Some(profile.with_extension("storage.json")),
                    },
                    window,
                    cx,
                )
            })
        })
        .unwrap()
    };
    settle(&mut cx);
    if getting_started::before_seeding(&mut cx, window, &runtime, &out) {
        return;
    }
    seed(&runtime, &out);
    settle(&mut cx);
    if coming::only_one_scene(&mut cx, window, &runtime, &out) {
        return;
    }
    if std::env::var("TAKEAWAY_SCREENS_ONLY").as_deref() == Ok("chat-edits") {
        chat_edits(&mut cx, window, &runtime, &out);
        return;
    }
    if std::env::var("TAKEAWAY_SCREENS_ONLY").as_deref() == Ok("ai-features") {
        ai_features(&mut cx, window, &runtime, profile.path(), &out);
        return;
    }
    if std::env::var("TAKEAWAY_SCREENS_ONLY").as_deref() == Ok("sounds") {
        open(&mut cx, window, Route::Settings("notifications".into()));
        capture(&mut cx, window, &out, "settings-sounds");
        open(&mut cx, window, Route::Empty);
        cx.update(|cx| {
            window
                .update(cx, |_, _, cx| {
                    desktop_gpui::application::tunes::show_tip(cx)
                })
                .unwrap();
        });
        settle(&mut cx);
        capture(&mut cx, window, &out, "sounds-tip");
        return;
    }
    if std::env::var("TAKEAWAY_SCREENS_ONLY").as_deref() == Ok("notes") {
        open(
            &mut cx,
            window,
            Route::Session(SessionId("s-critique".into())),
        );
        capture(&mut cx, window, &out, "note-summary");
        for (tab, name) in [
            (CLEAN_COPY_TAB, "note-clean-copy"),
            (TRANSCRIPT_TAB_AFTER, "note-transcript"),
            (MEMOS_TAB_AFTER, "note-memos"),
        ] {
            click(&mut cx, window, tab.0, tab.1);
            capture(&mut cx, window, &out, name);
        }
        return;
    }
    if std::env::var("TAKEAWAY_SCREENS_ONLY").as_deref() == Ok("meeting") {
        meeting(&mut cx, window, profile.path(), &out);
        return;
    }
    if std::env::var("TAKEAWAY_SCREENS_ONLY").as_deref() == Ok("action-items") {
        capture_action_items(&mut cx, window, &runtime, &out);
        return;
    }
    if std::env::var("TAKEAWAY_SCREENS_ONLY").as_deref() == Ok("onboarding") {
        capture_onboarding(&mut cx, window, &out);
        return;
    }
    // The screens that carry a painting: onboarding (including sign-in), the empty launcher and
    // About. Each is drawn once first, so its image has loaded by the capture that counts.
    if std::env::var("TAKEAWAY_SCREENS_ONLY").as_deref() == Ok("art") {
        open(&mut cx, window, Route::Empty);
        capture(&mut cx, window, &out, "empty");
        settle(&mut cx);
        capture(&mut cx, window, &out, "empty");
        let about = cx.update(desktop_gpui::application::about::open).unwrap();
        settle(&mut cx);
        capture_window(&mut cx, about.into(), &out, "about");
        settle(&mut cx);
        capture_window(&mut cx, about.into(), &out, "about");
        // Last, as in the full run: the window keeps drawing onboarding after its preview ends.
        capture_onboarding(&mut cx, window, &out);
        return;
    }
    if std::env::var("TAKEAWAY_SCREENS_ONLY").as_deref() == Ok("trial") {
        trials(&mut cx, window, &out);
        return;
    }
    if std::env::var("TAKEAWAY_SCREENS_ONLY").as_deref() == Ok("billing") {
        account_states(&mut cx, window, &out);
        return;
    }
    if std::env::var("TAKEAWAY_SCREENS_ONLY").as_deref() == Ok("settings") {
        settings_pages(&mut cx, window, &runtime, &out);
        developers(&mut cx, window, &runtime, &out);
        account_states(&mut cx, window, &out);
        detection(&mut cx, window, &out);
        imports_and_ticket(&mut cx, window, &out);
        return;
    }
    if std::env::var("TAKEAWAY_SCREENS_ONLY").as_deref() == Ok("invite") {
        cx.update_window(window.into(), |root, window, cx| {
            let root = root.downcast::<ApplicationView>().unwrap();
            root.read(cx)
                .workspace()
                .clone()
                .update(cx, |ws, cx| ws.open_invite(window, cx));
        })
        .unwrap();
        settle(&mut cx);
        capture(&mut cx, window, &out, "invite");
        return;
    }
    if std::env::var("TAKEAWAY_SCREENS_ONLY").as_deref() == Ok("notes-ui") {
        notes_ui(&mut cx, window, &runtime, &out);
        return;
    }
    if std::env::var("TAKEAWAY_SCREENS_ONLY").as_deref() == Ok("calendar-sleep") {
        calendar_sleep(&mut cx, window, &runtime, &out);
        return;
    }
    if std::env::var("TAKEAWAY_SCREENS_ONLY").as_deref() == Ok("zoom") {
        zoom(&mut cx, window, &out);
        return;
    }

    capture(&mut cx, window, &out, "main");
    type_text(&mut cx, window, &["cmd-k"]);
    capture(&mut cx, window, &out, "search");
    type_text(&mut cx, window, &["s", "y", "n", "c"]);
    capture(&mut cx, window, &out, "search-query");
    type_text(&mut cx, window, &["x"]);
    capture(&mut cx, window, &out, "search-none");
    type_text(&mut cx, window, &["escape"]);
    let (x, y) = HOME_SORT;
    click(&mut cx, window, x, y);
    pointer(&mut cx, window, x + 82., y + 44.);
    capture(&mut cx, window, &out, "sort-menu");
    click(&mut cx, window, x + 272., y + 85.);
    capture(&mut cx, window, &out, "folder-grouping");
    click(&mut cx, window, x, y);
    pointer(&mut cx, window, x + 82., y + 44.);
    click(&mut cx, window, x + 272., y + 53.);
    click(&mut cx, window, 94., 23.);
    capture(&mut cx, window, &out, "sidebar-collapsed");
    click(&mut cx, window, 94., 23.);
    pointer(&mut cx, window, HOME_ROW_X, 600.);
    scroll(&mut cx, window, -260.);
    capture(&mut cx, window, &out, "timeline-scrolled");
    scroll(&mut cx, window, 1000.);
    chat(&mut cx, window, |chat, window, cx| {
        chat.event(ChatEvent::Open, window, cx)
    });
    capture(&mut cx, window, &out, "chat-empty");
    chat(&mut cx, window, |chat, _, cx| chat.toggle_history(cx));
    capture(&mut cx, window, &out, "chat-history");
    chat(&mut cx, window, |chat, _, cx| {
        chat.select_group("g-launch".into(), cx)
    });
    capture(&mut cx, window, &out, "chat-thread");
    chat(&mut cx, window, |chat, _, cx| {
        chat.select_group("g-hiring".into(), cx)
    });
    capture(&mut cx, window, &out, "chat-activity");
    chat(&mut cx, window, |chat, _, cx| {
        chat.select_group("g-launch".into(), cx)
    });
    chat(&mut cx, window, |chat, window, cx| {
        chat.event(ChatEvent::OpenRightPanel, window, cx)
    });
    capture(&mut cx, window, &out, "chat-right");
    chat(&mut cx, window, |chat, window, cx| {
        chat.event(ChatEvent::Close, window, cx)
    });
    chat_composer(&mut cx, window, &runtime, &out);
    open(&mut cx, window, Route::Session(SessionId("s-sync".into())));
    click(&mut cx, window, NOTE_MORE.0, NOTE_MORE.1);
    capture(&mut cx, window, &out, "note-menu");
    open(
        &mut cx,
        window,
        Route::Session(SessionId("s-critique".into())),
    );
    capture(&mut cx, window, &out, "note-summary");
    click(&mut cx, window, CLEAN_COPY_TAB.0, CLEAN_COPY_TAB.1);
    capture(&mut cx, window, &out, "note-clean-copy");
    click(
        &mut cx,
        window,
        TRANSCRIPT_TAB_AFTER.0,
        TRANSCRIPT_TAB_AFTER.1,
    );
    capture(&mut cx, window, &out, "note-transcript");
    click(&mut cx, window, MEMOS_TAB_AFTER.0, MEMOS_TAB_AFTER.1);
    capture(&mut cx, window, &out, "note-memos");
    // With the sidebar collapsed, the header starts after its toggle.
    click(&mut cx, window, 94., 23.);
    capture(&mut cx, window, &out, "note-sidebar-collapsed");
    click(&mut cx, window, 94., 23.);
    // Typing "/" after the customer note's first line opens the slash menu.
    open(
        &mut cx,
        window,
        Route::Session(SessionId("s-customer".into())),
    );
    click(&mut cx, window, 850., 70.);
    type_text(&mut cx, window, &["space", "/"]);
    capture(&mut cx, window, &out, "note-slash");
    // Later captures (find and replace) show this memo as seeded.
    type_text(&mut cx, window, &["escape", "backspace", "backspace"]);
    // Recently opened notes lead the dialog, opened from the sidebar's search button; the
    // arrows move the selection.
    for id in ["s-hiring", "s-pricing", "s-offsite", "s-customer", "s-sync"] {
        open(&mut cx, window, Route::Session(SessionId(id.into())));
    }
    click(&mut cx, window, 122., 23.);
    capture(&mut cx, window, &out, "search-recent");
    type_text(&mut cx, window, &["down", "down"]);
    capture(&mut cx, window, &out, "search-keyboard");
    // A word said inside notes, never in a title: the In meetings group finds it. The index
    // is built now rather than by the background indexer, which the test clock doesn't run.
    if let Ok(reply) = runtime.sync_search() {
        let _ = futures::executor::block_on(reply.receive());
    }
    type_text(&mut cx, window, &["b", "l", "o", "c", "k", "e", "r", "s"]);
    settle(&mut cx);
    capture(&mut cx, window, &out, "search-content");
    type_text(&mut cx, window, &["escape"]);
    meeting(&mut cx, window, profile.path(), &out);
    transcript_files(&mut cx, window, profile.path(), &out);
    dictation(&mut cx, &out);
    timeline_details(&mut cx, window, &out);
    calendar_depth(&mut cx, window, &out);
    note_depth(&mut cx, window, &out);
    toasts(&mut cx, window, &out);
    meeting_records(&mut cx, window, &runtime, profile.path(), &out);
    locks(&mut cx, window, &runtime, &out);
    note_header(&mut cx, window, &out);
    note_windows(&mut cx, window, &out);
    find_replace(&mut cx, window, &out);
    for (name, route) in [
        ("note", Route::Session(SessionId("s-sync".into()))),
        (
            "note-markdown",
            Route::Session(SessionId("s-korean".into())),
        ),
        (
            "note-typography",
            Route::Session(SessionId("s-typography".into())),
        ),
        ("note-empty", Route::Session(SessionId("s-welcome".into()))),
        ("calendar", Route::Calendar),
        ("templates", Route::Templates),
        ("folders", Route::Folders),
        ("settings", Route::Settings("app".into())),
    ] {
        open(&mut cx, window, route);
        capture(&mut cx, window, &out, name);
        if name == "folders" {
            templates_and_folders(&mut cx, window, &out);
        }
    }
    settings_pages(&mut cx, window, &runtime, &out);
    developers(&mut cx, window, &runtime, &out);
    chat_edits(&mut cx, window, &runtime, &out);
    account_states(&mut cx, window, &out);
    detection(&mut cx, window, &out);
    polish(&mut cx, window, &out);
    imports_and_ticket(&mut cx, window, &out);
    app_links_and_transcript_selection(&mut cx, window, &out);
    ai_features(&mut cx, window, &runtime, profile.path(), &out);
    zoom(&mut cx, window, &out);
    memo_templates_narrow(&mut cx, window, &runtime, &out);
    settings_narrow(&mut cx, window, &out);
    capture_onboarding(&mut cx, window, &out);
}

/// Every settings page, and the provider menus under Transcription.
fn settings_pages(
    cx: &mut HeadlessAppContext,
    window: WindowHandle<ApplicationView>,
    runtime: &RuntimeHandle,
    out: &std::path::Path,
) {
    // Show Settings as a hosted trial/plan user sees it: Takeaway selected, with the
    // on-device and own-key routes still one click away.
    sql(
        runtime,
        "INSERT OR REPLACE INTO app_settings (id, value_json) VALUES
            ('current_stt_provider', '\"takeaway\"'), ('current_stt_model', '\"cloud\"'),
            ('current_llm_provider', '\"takeaway\"'), ('current_llm_model', '\"Auto\"')",
    );
    for page in [
        "account",
        "billing",
        "insights",
        "appearance",
        "notifications",
        "transcription",
        "dictation",
        "intelligence",
        "dictionary",
        "meetings",
        "imports",
        "privacy",
        "permissions",
        "developers",
    ] {
        open(cx, window, Route::Settings(page.into()));
        capture(cx, window, out, &format!("settings-{page}"));
        if page == "transcription" {
            provider_menus(cx, window, runtime, out);
        }
    }
}

/// UI zoom. Headless windows skip the platform adapter that zooms real windows
/// (`desktop_gpui::zoom`), so `zoom_window` gives a window the geometry the adapter reports:
/// 1/factor of its real size at factor times the 2x scale. Captures keep the real size's 2x
/// pixels.
fn zoom(cx: &mut HeadlessAppContext, window: WindowHandle<ApplicationView>, out: &std::path::Path) {
    use desktop_gpui::dictation::{
        controller::Phase,
        overlay::{self, DictationBar, Panel},
    };
    let main: AnyWindowHandle = window.into();
    let real = size(px(WINDOW.0), px(WINDOW.1));
    for (factor, route, name) in [
        (
            0.5,
            Route::Session(SessionId("s-sync".into())),
            "zoom-50-note",
        ),
        (
            1.5,
            Route::Session(SessionId("s-sync".into())),
            "zoom-150-note",
        ),
        (
            2.,
            Route::Session(SessionId("s-sync".into())),
            "zoom-200-note",
        ),
        (
            3.,
            Route::Session(SessionId("s-sync".into())),
            "zoom-300-note",
        ),
        (1.5, Route::Calendar, "zoom-150-calendar"),
        (1.5, Route::Settings("app".into()), "zoom-150-settings"),
    ] {
        open(cx, window, route);
        zoom_window(cx, main, real, factor);
        shoot(cx, main, out, name);
    }
    zoom_window(cx, main, real, 1.);

    let before = cx.update(|cx| cx.windows());
    let id = SessionId("s-sync".into());
    cx.update(|cx| {
        window
            .update(cx, |root, _, cx| {
                root.workspace().update(cx, |_, cx| {
                    cx.emit(desktop_gpui::workspace::WorkspaceAction::OpenNoteWindow(id))
                })
            })
            .unwrap()
    });
    settle(cx);
    let note = cx
        .update(|cx| cx.windows())
        .into_iter()
        .find(|candidate| !before.contains(candidate))
        .expect("the note opens in a new window");
    let real = cx
        .update_window(note, |_, window, _| window.bounds().size)
        .unwrap();
    zoom_window(cx, note, real, 1.5);
    shoot(cx, note, out, "zoom-150-note-window");
    cx.update_window(note, |_, window, _| window.remove_window())
        .unwrap();

    // Content-sized windows open at their zoomed size (`zoom::window_size`).
    let panel = Panel {
        owner: "system-dictation:screens".into(),
        phase: Phase::Recording,
        amplitude: 0.45,
        microphone: "Default microphone".into(),
        preview_enabled: true,
        text: "Let's move the launch review to Thursday so design can join, and".into(),
        partial: "send the agenda to".into(),
        expanded: true,
        ..Panel::default()
    };
    let size = cx.update(|cx| zoom::window_size(overlay::size(panel.expanded), cx));
    let bar = cx
        .open_window(size, move |_, cx| cx.new(|_| DictationBar::new(panel)))
        .unwrap();
    zoom_window(cx, bar.into(), size, 1.5);
    shoot(cx, bar.into(), out, "zoom-150-dictation");
    cx.update_window(bar.into(), |_, window, _| window.remove_window())
        .unwrap();

    let mut live = recording(SessionId("s-standup".into()), SessionMode::Active);
    live.amplitude = 0.35;
    set_live(cx, Some(live));
    let state = cx.update(|cx| LiveState::global(cx).unwrap());
    let size = cx.update(|cx| zoom::window_size(container_size(false, false), cx));
    let bar = cx
        .open_window(size, move |_, cx| cx.new(|cx| FloatingBar::new(state, cx)))
        .unwrap();
    zoom_window(cx, bar.into(), size, 1.5);
    shoot(cx, bar.into(), out, "zoom-150-floating");
    cx.update_window(bar.into(), |_, window, _| window.remove_window())
        .unwrap();
    set_live(cx, None);
    cx.update(|cx| zoom::set(1., cx));
    settle(cx);
}

/// The first headless frame is unzoomed, and content-sized bars resize themselves to it, so the
/// real size is passed in rather than read back.
fn zoom_window(
    cx: &mut HeadlessAppContext,
    window: AnyWindowHandle,
    real: gpui::Size<gpui::Pixels>,
    factor: f32,
) {
    cx.update(|cx| zoom::set(factor, cx));
    // Flushes what that frame and `zoom::set` deferred before the geometry changes.
    cx.update_window(window, |_, _, _| {}).unwrap();
    cx.update_window(window, |_, window, cx| {
        window.resize(real.map(|length| length / factor));
        window.bounds_changed(cx);
        window.set_scale_factor(2. * factor);
        // The capture target keeps the real size; GPUI keeps the zoomed viewport.
        window.resize(real);
    })
    .unwrap();
    settle(cx);
}

/// App-link chips in a memo (`170-app-links.sql`), revealed at the end of the timeline, and the
/// transcript's selection bar over two adjacent segments, then its speaker picker.
fn app_links_and_transcript_selection(
    cx: &mut HeadlessAppContext,
    window: WindowHandle<ApplicationView>,
    out: &std::path::Path,
) {
    open(cx, window, Route::Session(SessionId("s-links".into())));
    capture(cx, window, out, "note-app-links");
    open(cx, window, Route::Session(SessionId("s-vendor".into())));
    click(cx, window, TRANSCRIPT_TAB_AFTER.0, TRANSCRIPT_TAB_AFTER.1);
    click(cx, window, TRANSCRIPT_TAB_AFTER.0, TRANSCRIPT_TAB_AFTER.1);
    // The select circles of "It does." (Speaker 1) and the Speaker 2 segment after it.
    click(cx, window, 301., 473.);
    click(cx, window, 301., 542.);
    capture(cx, window, out, "transcript-selection-bar");
    click(cx, window, 602., 640.);
    capture(cx, window, out, "transcript-selection-speaker");
    type_text(cx, window, &["escape"]);
    click(cx, window, TRANSCRIPT_TAB_AFTER.0, TRANSCRIPT_TAB_AFTER.1);
}

/// Settings › Transcription's provider and model menus, which are at least as wide as their
/// triggers. Picking Deepgram saves it, so its rows are removed again afterwards.
fn provider_menus(
    cx: &mut HeadlessAppContext,
    window: WindowHandle<ApplicationView>,
    runtime: &RuntimeHandle,
    out: &std::path::Path,
) {
    click(cx, window, 350., 143.);
    capture(cx, window, out, "settings-transcription-provider-menu");
    type_text(cx, window, &["escape"]);
    click(cx, window, 350., 143.);
    // Deepgram, the fifth provider.
    click(cx, window, 350., 357.);
    click(cx, window, 700., 143.);
    capture(cx, window, out, "settings-transcription-model-menu");
    type_text(cx, window, &["escape"]);
    sql(
        runtime,
        "DELETE FROM app_settings WHERE id IN ('current_stt_provider', 'current_stt_model', 'ai_provider:stt:deepgram')",
    );
}

/// A file picker that never opens: a stray click cannot show an OS dialog.
struct NoFiles;

impl desktop_gpui::meeting::upload::Files for NoFiles {
    fn pick(
        &self,
        _: desktop_gpui::platform::dialogs::Picker,
        _: &mut gpui::App,
    ) -> futures::future::LocalBoxFuture<'static, desktop_runtime::Result<Option<PathBuf>>> {
        Box::pin(async { Ok(None) })
    }

    fn open_folder(&self, _: &std::path::Path, _: &mut gpui::App) {}
}

/// Hold the fake model's brief and summary halfway until their streaming captures are taken.
static BRIEF_GATE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static SUMMARY_GATE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Holds the summary's first words, so its "Writing your notes" state can be captured.
static WRITING_GATE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn gated(
    first: &'static str,
    rest: &'static str,
    gate: &'static std::sync::atomic::AtomicBool,
) -> futures::stream::BoxStream<
    'static,
    desktop_runtime::Result<desktop_gpui::meeting::ai::ProviderEvent>,
> {
    use desktop_gpui::meeting::ai::ProviderEvent;
    use futures::StreamExt;
    let rest = futures::stream::once(async move {
        while !gate.load(std::sync::atomic::Ordering::Acquire) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Ok(ProviderEvent::Text(rest.into()))
    });
    futures::stream::iter([Ok(ProviderEvent::Text(first.into()))])
        .chain(rest)
        .boxed()
}

/// Replies with a pre-meeting brief to structured requests and a summary otherwise.
struct ScreensModel;

impl desktop_gpui::meeting::ai::ProviderAdapter for ScreensModel {
    fn stream(
        &self,
        request: desktop_gpui::meeting::ai::Request,
    ) -> futures::future::BoxFuture<
        'static,
        desktop_runtime::Result<
            futures::stream::BoxStream<
                'static,
                desktop_runtime::Result<desktop_gpui::meeting::ai::ProviderEvent>,
            >,
        >,
    > {
        let structured = request.structured.is_some();
        Box::pin(async move {
            Ok(if structured {
                gated(
                    r#"{"opener": "Confirm the 15% annual discount holds through Q3", "bullets": ["Maya owns the revised pricing page copy", "#,
                    r#""Legal still has to approve the reseller terms", "Listen for whether Sam needs the discount in writing"]}"#,
                    &BRIEF_GATE,
                )
            } else {
                {
                    use futures::StreamExt;
                    futures::stream::once(async {
                        while !WRITING_GATE.load(std::sync::atomic::Ordering::Acquire) {
                            tokio::time::sleep(Duration::from_millis(10)).await;
                        }
                    })
                    .filter_map(|_| async { None })
                    .chain(gated(
                        "## Vendor terms\n\n- Globex offered net-60 payment terms for the annual contract.\n- Support moves to a shared Slack channel next month.\n",
                        "\n## Next steps\n\n- Send the signed order form by Friday.",
                        &SUMMARY_GATE,
                    ))
                    .boxed()
                }
            })
        })
    }
}

/// The upcoming meeting's "Create a brief" suggestion and the streamed brief, the
/// participants' "Enhance contact" sparkle, and the summary streaming once an uploaded
/// recording is transcribed, all with fake models. The records are added late and removed
/// after; `ai-features.sqlite` keeps the same rows for other renderers.
fn ai_features(
    cx: &mut HeadlessAppContext,
    window: WindowHandle<ApplicationView>,
    runtime: &RuntimeHandle,
    profile: &std::path::Path,
    out: &std::path::Path,
) {
    script(runtime, include_str!("screens/late/ai-features.sql"));
    let copy = out.join("ai-features.sqlite");
    let _ = std::fs::remove_file(&copy);
    let copy = copy.to_string_lossy().into_owned();
    let reply = runtime
        .submit(move |services| async move {
            sqlx::query("VACUUM INTO ?")
                .bind(copy)
                .execute(services.db.pool())
                .await
                .map_err(|error| ServiceError::Failed(error.to_string().into()))?;
            Ok(())
        })
        .unwrap();
    futures::executor::block_on(reply.receive()).unwrap();
    cx.update(|cx| {
        use desktop_gpui::meeting::{ai, ai_view::AiViewServices, context, tools};
        let approvals = tools::Approvals::default();
        cx.set_global(AiViewServices {
            ai: Arc::new(
                ai::AiServices::new(
                    runtime.clone(),
                    Arc::new(|_| {
                        Box::pin(async {
                            Ok(Arc::new(ScreensModel) as Arc<dyn ai::ProviderAdapter>)
                        })
                    }),
                    tools::executor(runtime.clone(), approvals.clone()),
                    Arc::new(|_| false),
                )
                .unwrap(),
            ),
            context: context::resolver(runtime.clone()),
            approvals,
        });
    });
    open(
        cx,
        window,
        Route::Session(SessionId("s-ai-followup".into())),
    );
    capture(cx, window, out, "ai-brief-suggestion");
    click(cx, window, NOTE_MORE.0, NOTE_MORE.1);
    click(cx, window, MEETING_INFO.0, MEETING_INFO.1);
    capture(cx, window, out, "ai-meeting-info");
    click(cx, window, ENHANCE_SAM.0, ENHANCE_SAM.1);
    capture(cx, window, out, "ai-contact-enhanced");
    // A click outside closes the menus; Escape would reach history when no menu takes it.
    click(cx, window, 700., 500.);
    click(cx, window, BRIEF.0, BRIEF.1);
    capture(cx, window, out, "ai-brief-streaming");
    BRIEF_GATE.store(true, std::sync::atomic::Ordering::Release);
    settle(cx);
    capture(cx, window, out, "ai-brief");

    // An uploaded recording of a blank note: its transcript lands, then the summary.
    let recording = profile.join("Vendor call.wav");
    std::fs::write(&recording, wav(8)).unwrap();
    let words = "Globex offered net sixty payment terms for the annual contract and support moves to a shared Slack channel next month so please send the signed order form by Friday";
    let transcriber: Transcriber = Arc::new(
        move |_: SessionId,
              _: PathBuf,
              progress: Progress,
              _: Warn,
              _: CancellationToken|
              -> Pending {
            use speech_interface::batch::{Alternatives, Channel, Response, Results, Word};
            let response = Response {
                metadata: serde_json::json!({}),
                results: Results {
                    channels: vec![Channel {
                        alternatives: vec![Alternatives {
                            transcript: words.into(),
                            confidence: 1.,
                            words: words
                                .split(' ')
                                .enumerate()
                                .map(|(index, word)| Word {
                                    word: word.to_lowercase(),
                                    start: index as f64 * 0.3,
                                    end: index as f64 * 0.3 + 0.25,
                                    confidence: 1.,
                                    channel: 0,
                                    speaker: Some(index / 12 % 2),
                                    punctuated_word: Some(word.into()),
                                })
                                .collect(),
                        }],
                    }],
                },
            };
            progress(1.);
            Box::pin(async move {
                Ok(Transcription {
                    response,
                    provider: "deepgram".into(),
                    model: "nova-3".into(),
                })
            })
        },
    );
    cx.update(|cx| cx.set_global(TranscriberGlobal(transcriber)));
    let upload = SessionId("s-blank-upload".into());
    open(cx, window, Route::Session(upload.clone()));
    cx.update(|cx| {
        let uploads = desktop_gpui::meeting::upload::Uploads::global(cx);
        uploads.update(cx, |uploads, cx| {
            uploads.drop_audio(runtime, upload.clone(), recording.clone(), cx)
        });
    });
    settle(cx);
    settle(cx);
    // Clean notes wait for "Generate clean notes" once the transcript lands.
    click(cx, window, 672., 340.);
    capture(cx, window, out, "ai-upload-summary-writing");
    WRITING_GATE.store(true, std::sync::atomic::Ordering::Release);
    settle(cx);
    settle(cx);
    capture(cx, window, out, "ai-upload-summary");
    SUMMARY_GATE.store(true, std::sync::atomic::Ordering::Release);
    settle(cx);

    script(
        runtime,
        "DELETE FROM session_participants WHERE id IN ('sp-ai-maya', 'sp-ai-sam');
         DELETE FROM sessions WHERE id = 's-ai-followup';
         DELETE FROM events WHERE id = 'evt-ai-followup';
         DELETE FROM humans WHERE id = 'h-ai-sam';
         DELETE FROM session_documents WHERE id = 'd-ai-pricing-summary' OR session_id IN ('s-ai-followup', 's-blank-upload');
         DELETE FROM transcripts WHERE session_id = 's-blank-upload';",
    );
}

/// The memo's "Create a brief" row, the note menu's Meeting info row and Sam's sparkle, by
/// window position.
const BRIEF: (f32, f32) = (430., 104.);
const MEETING_INFO: (f32, f32) = (930., 65.);
const ENHANCE_SAM: (f32, f32) = (783., 199.);
/// App toasts, stacked and expanded on hover; a timeline delete's Undo toast and its undo;
/// and the multi-selection's delete confirmation.
fn toasts(
    cx: &mut HeadlessAppContext,
    window: WindowHandle<ApplicationView>,
    out: &std::path::Path,
) {
    use desktop_gpui::application::toasts::{self, Toast};
    open(cx, window, Route::Empty);
    // Opening older notes scrolled Home's list; back to its top.
    scroll(cx, window, 5000.);
    // "Welcome to Takeaway" in the list: Delete Note is its menu's third item.
    right_click(cx, window, HOME_ROW_X, HOME_WELCOME);
    type_text(cx, window, &["down", "down", "enter"]);
    capture(cx, window, out, "toast-undo");
    pointer(cx, window, 734., 560.);
    capture(cx, window, out, "toast-undo-hover");
    click(cx, window, 821., 611.);
    capture(cx, window, out, "toast-undo-restored");
    open(cx, window, Route::Empty);
    scroll(cx, window, 5000.);
    // "Design standup" and "Welcome to Takeaway".
    modified_click(cx, window, HOME_ROW_X, HOME_STANDUP);
    modified_click(cx, window, HOME_ROW_X, HOME_WELCOME);
    type_text(cx, window, &["backspace"]);
    capture(cx, window, out, "delete-confirm");
    type_text(cx, window, &["escape"]);
    // An empty spot in Home's top bar clears the selection.
    click(cx, window, 700., 22.);
    cx.update(|cx| {
        toasts::show(Toast::success("Note copied to clipboard").id("copied"), cx);
        toasts::show(
            Toast::error("Could not delete this note. Please try again.").id("failed"),
            cx,
        );
    });
    pointer(cx, window, 300., 300.);
    capture(cx, window, out, "toast-stack");
    cx.update(|cx| {
        toasts::dismiss("copied", cx);
        toasts::dismiss("failed", cx);
        window
            .update(cx, |_, _, cx| {
                desktop_gpui::application::tunes::show_tip(cx)
            })
            .unwrap();
    });
    capture(cx, window, out, "toast-sounds-tip");
    cx.update(|cx| {
        toasts::dismiss("sounds-tip", cx);
        toasts::show(Toast::success("Note copied to clipboard").id("copied"), cx);
        toasts::show(
            Toast::error("Could not delete this note. Please try again.").id("failed"),
            cx,
        );
    });
    pointer(cx, window, 734., 560.);
    capture(cx, window, out, "toast-stack-hover");
    cx.update(|cx| {
        toasts::dismiss("copied", cx);
        toasts::dismiss("failed", cx);
    });
    pointer(cx, window, 300., 300.);
}

fn modified_click(
    cx: &mut HeadlessAppContext,
    window: WindowHandle<ApplicationView>,
    x: f32,
    y: f32,
) {
    let position = point(px(x), px(y));
    let modifiers = Modifiers::command();
    input(
        cx,
        window,
        [
            PlatformInput::MouseMove(MouseMoveEvent {
                position,
                pressed_button: None,
                modifiers,
            }),
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position,
                modifiers,
                click_count: 1,
                first_mouse: false,
            }),
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position,
                modifiers,
                click_count: 1,
            }),
        ],
    );
}

/// Microphone detection under Notifications, scrolled into view, then the excluded-apps search.
fn detection(
    cx: &mut HeadlessAppContext,
    window: WindowHandle<ApplicationView>,
    out: &std::path::Path,
) {
    open(cx, window, Route::Settings("notifications".into()));
    input(
        cx,
        window,
        [PlatformInput::Scroll(ScrollEvent {
            position: point(px(600.), px(300.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(-2000.))),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Moved,
            source: ScrollSource::Pointer,
        })],
    );
    capture(cx, window, out, "settings-notifications-detection");
    click(cx, window, 450., 544.);
    capture(cx, window, out, "settings-notifications-exclude");
    type_text(cx, window, &["escape"]);
}

/// The memo's shared screens and meeting chat. The records are added late so no other
/// screen changes; `meeting-records.sqlite` keeps the same rows for other renderers. There
/// are no attachment files, so the tiles are empty.
fn meeting_records(
    cx: &mut HeadlessAppContext,
    window: WindowHandle<ApplicationView>,
    runtime: &RuntimeHandle,
    profile: &std::path::Path,
    out: &std::path::Path,
) {
    sql(runtime, include_str!("screens/late/meeting-records.sql"));
    let copy = out.join("meeting-records.sqlite");
    let _ = std::fs::remove_file(&copy);
    let copy = copy.to_string_lossy().into_owned();
    let reply = runtime
        .submit(move |services| async move {
            sqlx::query("VACUUM INTO ?")
                .bind(copy)
                .execute(services.db.pool())
                .await
                .map_err(|error| ServiceError::Failed(error.to_string().into()))?;
            Ok(())
        })
        .unwrap();
    futures::executor::block_on(reply.receive()).unwrap();
    open(cx, window, Route::Session(SessionId("s-sync".into())));
    capture(cx, window, out, "note-meeting-records");
    // Scrolls the shared screens to a fixed height.
    wheel(cx, window, (600., 350.), -233.);
    capture(cx, window, out, "note-meeting-records-scrolled");
    sql(
        runtime,
        "UPDATE session_documents SET deleted_at = '2026-11-17T11:00:00Z'
        WHERE kind IN ('meeting_chat', 'meeting_screen')",
    );
    // A captured frame on disk, which only the native capture can show. Attachments live
    // under UUID notes, which the seeded library does not use.
    const NOTE: &str = "6b3f7a52-1c4e-4f0a-9d2b-7e5c8a1f3d40";
    sql(
        runtime,
        "INSERT INTO sessions (id, title, created_at, started_at, ended_at, folder_path) VALUES
            ('6b3f7a52-1c4e-4f0a-9d2b-7e5c8a1f3d40', 'Design review', '2026-11-17T10:00:00Z',
             '2026-11-17T10:00:00Z', '', '')",
    );
    sql(
        runtime,
        "INSERT INTO session_documents (id, session_id, kind, body_format, body) VALUES
            ('6b3f7a52-1c4e-4f0a-9d2b-7e5c8a1f3d40', '6b3f7a52-1c4e-4f0a-9d2b-7e5c8a1f3d40',
             'note', 'prosemirror_json',
             '{\"type\":\"doc\",\"content\":[{\"type\":\"paragraph\",\"content\":[{\"type\":\"text\",\"text\":\"Walked through the new onboarding flow.\"}]}]}')",
    );
    let attachments =
        desktop_gpui::editor::AttachmentService::new(runtime.clone(), profile.join("vault"));
    let mut frame = image::RgbaImage::from_pixel(640, 360, image::Rgba([241, 245, 249, 255]));
    for (x, y, pixel) in frame.enumerate_pixels_mut() {
        if (40..600).contains(&x) && (40..90).contains(&y) {
            *pixel = image::Rgba([30, 41, 59, 255]);
        } else if (40..380).contains(&x) && (130..320).contains(&y) {
            *pixel = image::Rgba([99, 102, 241, 255]);
        }
    }
    let mut png = Vec::new();
    frame
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    let saved = futures::executor::block_on(attachments.import_bytes(
        SessionId(NOTE.into()),
        "shared-screen-2026-11-17T10-04-00-000Z.png".into(),
        png,
    ))
    .unwrap();
    let id = saved.id.clone();
    let reply = runtime
        .submit(move |services| async move {
            services
                .executor
                .execute_transaction(vec![
                    desktop_gpui::meeting::schedule::records::screen_statement(
                        NOTE,
                        &id,
                        Some(&desktop_gpui::meeting::schedule::apps::MeetingPlatform::Zoom),
                        640,
                        360,
                        "2026-11-17T10:04:00.000Z",
                        9,
                    ),
                ])
                .await
                .map_err(|error| ServiceError::Failed(error.to_string().into()))?;
            Ok(())
        })
        .unwrap();
    futures::executor::block_on(reply.receive()).unwrap();
    open(cx, window, Route::Session(SessionId(NOTE.into())));
    capture(cx, window, out, "note-meeting-records-image");
    sql(
        runtime,
        "UPDATE sessions SET deleted_at = '2026-11-17T11:00:00Z'
        WHERE id = '6b3f7a52-1c4e-4f0a-9d2b-7e5c8a1f3d40'",
    );
    open(cx, window, Route::Session(SessionId("s-sync".into())));
}

/// Device authentication that declines, so lock screens stay up.
struct DecliningAuth;

impl desktop_gpui::platform::device_auth::DeviceAuth for DecliningAuth {
    fn available(&self) -> bool {
        true
    }

    fn authenticate(&self, _: &str) -> futures::channel::oneshot::Receiver<bool> {
        let (sender, receiver) = futures::channel::oneshot::channel();
        let _ = sender.send(false);
        receiver
    }
}

/// A locked note in the timeline, its menus and lock screen, then the app lock screen.
fn locks(
    cx: &mut HeadlessAppContext,
    window: WindowHandle<ApplicationView>,
    runtime: &RuntimeHandle,
    out: &std::path::Path,
) {
    use desktop_gpui::{application::lock, platform::device_auth};
    cx.update(|cx| {
        cx.set_global(device_auth::Installed(Arc::new(DecliningAuth)));
        lock::refresh_availability(cx);
    });
    sql(
        runtime,
        "UPDATE sessions SET locked = 1 WHERE id = 's-standup'",
    );
    open(cx, window, Route::Session(SessionId("s-sync".into())));
    click(cx, window, NOTE_MORE.0, NOTE_MORE.1);
    capture(cx, window, out, "lock-note-menu");
    type_text(cx, window, &["escape"]);
    // The locked "Design standup" in Home's list, and its menu.
    open(cx, window, Route::Empty);
    scroll(cx, window, 5000.);
    capture(cx, window, out, "lock-timeline");
    right_click(cx, window, HOME_ROW_X, HOME_STANDUP);
    capture(cx, window, out, "lock-context-menu");
    type_text(cx, window, &["escape"]);
    open(cx, window, Route::Session(SessionId("s-standup".into())));
    capture(cx, window, out, "lock-note");
    sql(
        runtime,
        "INSERT INTO app_settings (id, value_json) VALUES ('lock_app', 'true') ON CONFLICT(id) DO UPDATE SET value_json = 'true'",
    );
    settle(cx);
    capture(cx, window, out, "lock-app");
    sql(
        runtime,
        "UPDATE app_settings SET value_json = 'false' WHERE id = 'lock_app'",
    );
    sql(
        runtime,
        "UPDATE sessions SET locked = 0 WHERE id = 's-standup'",
    );
    cx.update(|cx| {
        cx.remove_global::<device_auth::Installed>();
        lock::refresh_availability(cx);
    });
    settle(cx);
}

fn capture_window(
    cx: &mut HeadlessAppContext,
    window: AnyWindowHandle,
    out: &std::path::Path,
    name: &str,
) {
    cx.update_window(window, |_, window, cx| window.draw(cx).clear(cx))
        .unwrap();
    let image = cx.capture_screenshot(window).unwrap();
    let path = out.join(format!("{name}.png"));
    image.save(&path).unwrap();
    println!("{}", path.display());
}

/// A model that proposes a summary edit, then answers once the edit is decided.
struct EditingModel;

impl desktop_gpui::meeting::ai::ProviderAdapter for EditingModel {
    fn stream(
        &self,
        request: desktop_gpui::meeting::ai::Request,
    ) -> futures::future::BoxFuture<
        'static,
        desktop_runtime::Result<
            futures::stream::BoxStream<
                'static,
                desktop_runtime::Result<desktop_gpui::meeting::ai::ProviderEvent>,
            >,
        >,
    > {
        use desktop_gpui::meeting::ai::{Part, ProviderEvent};
        use futures::StreamExt;
        let decided = request
            .messages
            .iter()
            .flat_map(|message| &message.parts)
            .any(|part| matches!(part, Part::Tool { .. }));
        Box::pin(async move {
            let event = if decided {
                ProviderEvent::Text("I shortened the **Design critique** summary.".into())
            } else {
                ProviderEvent::Tool {
                    call_id: "call-live-summary".into(),
                    name: "edit_summary".into(),
                    input: serde_json::json!({"content": "## Decisions\n\n- Ship the simplified onboarding next release.\n- The calendar step stays optional.\n\n## Follow-ups\n\nMina shares updated mocks by Friday."}),
                }
            };
            Ok(futures::stream::iter([Ok(event)]).boxed())
        })
    }
}

/// Chat edit review: the note's pending-edits banner, the Edit tab's diff, saved tool cards,
/// and a live summary edit waiting for review, then applied.
fn chat_edits(
    cx: &mut HeadlessAppContext,
    window: WindowHandle<ApplicationView>,
    runtime: &RuntimeHandle,
    out: &std::path::Path,
) {
    let fixture = include_str!("screens/chat-edits/fixture.sql");
    let reply = runtime
        .submit(move |services| async move {
            sqlx::raw_sql(sqlx::AssertSqlSafe(fixture))
                .execute(services.db.pool())
                .await
                .map_err(|error| ServiceError::Failed(error.to_string().into()))?;
            Ok(())
        })
        .unwrap();
    futures::executor::block_on(reply.receive()).unwrap();
    open(cx, window, Route::Session(SessionId("s-sync".into())));
    capture(cx, window, out, "note-pending-edits");
    open(cx, window, Route::Edit("p-sync-memo".into()));
    capture(cx, window, out, "edit-review-memo");
    open(cx, window, Route::Edit("p-critique-summary".into()));
    capture(cx, window, out, "edit-review-summary");

    open(cx, window, Route::Empty);
    chat(cx, window, |chat, window, cx| {
        chat.event(ChatEvent::Open, window, cx)
    });
    chat(cx, window, |chat, _, cx| {
        chat.select_group("g-edits".into(), cx)
    });
    capture(cx, window, out, "chat-tools");
    chat(cx, window, |chat, _, cx| {
        chat.toggle_activity("m-edits-2", cx)
    });
    // Clicking "Activity" scrolls the thread to its top.
    wheel(cx, window, (500., 300.), 5000.);
    capture(cx, window, out, "chat-tools-activity");
    chat(cx, window, |chat, window, cx| {
        chat.new_chat(cx);
        chat.event(ChatEvent::Close, window, cx)
    });

    // A live edit: the review tab opens and the chat card waits with Decline / Apply.
    cx.update(|cx| {
        use desktop_gpui::meeting::{ai, ai_view::AiViewServices, context, tools};
        let approvals = tools::Approvals::default();
        let services = AiViewServices {
            ai: Arc::new(
                ai::AiServices::new(
                    runtime.clone(),
                    Arc::new(|_| {
                        Box::pin(async {
                            Ok(Arc::new(EditingModel) as Arc<dyn ai::ProviderAdapter>)
                        })
                    }),
                    tools::executor(runtime.clone(), approvals.clone()),
                    Arc::new(|_| false),
                )
                .unwrap(),
            ),
            context: context::resolver(runtime.clone()),
            approvals,
        };
        cx.set_global(services);
    });
    open(cx, window, Route::Session(SessionId("s-critique".into())));
    chat(cx, window, |chat, window, cx| {
        chat.event(ChatEvent::Open, window, cx)
    });
    write(cx, window, "Make the summary shorter");
    type_text(cx, window, &["enter"]);
    capture(cx, window, out, "chat-edit-pending");
    cx.update(|cx| {
        let workspace = window
            .update(cx, |root, _, _| root.workspace().downgrade())
            .unwrap();
        desktop_gpui::workspace::edit_review::decide(
            runtime.clone(),
            workspace,
            "call-live-summary".into(),
            true,
            cx,
        )
        .detach();
    });
    settle(cx);
    capture(cx, window, out, "note-edit-applied");
    // Returning to the note closed chat; reopened, the card shows the result.
    chat(cx, window, |chat, window, cx| {
        chat.event(ChatEvent::Open, window, cx)
    });
    capture(cx, window, out, "chat-edit-applied");
    chat(cx, window, |chat, window, cx| {
        chat.event(ChatEvent::Close, window, cx)
    });
}

/// ⌘F over the customer memo, then ⌘H's replace row; Esc closes the bar.
fn find_replace(
    cx: &mut HeadlessAppContext,
    window: WindowHandle<ApplicationView>,
    out: &std::path::Path,
) {
    open(cx, window, Route::Session(SessionId("s-customer".into())));
    click(cx, window, 850., 70.);
    type_text(cx, window, &["cmd-f"]);
    write(cx, window, "an");
    capture(cx, window, out, "note-find");
    type_text(cx, window, &["enter"]);
    capture(cx, window, out, "note-find-next");
    type_text(cx, window, &["cmd-h"]);
    capture(cx, window, out, "note-find-replace");
    type_text(cx, window, &["escape"]);
    // With focus outside the note (the workspace, as after a sidebar click), ⌘H still opens
    // replace, through a window-wide listener, instead of reaching Hide Takeaway.
    let window_handle: AnyWindowHandle = window.into();
    let handled = cx
        .update_window(window_handle, |root, window, cx| {
            let root = root.downcast::<ApplicationView>().unwrap();
            let focus = root.read(cx).workspace().focus_handle(cx);
            window.focus(&focus, cx);
            window.draw(cx).clear(cx);
            window.dispatch_keystroke(gpui::Keystroke::parse("cmd-h").unwrap(), cx)
        })
        .unwrap();
    // A visual run keeps going; the shortcut itself is checked by its own test.
    if handled {
        settle(cx);
        capture(cx, window, out, "note-replace-from-workspace");
        type_text(cx, window, &["escape"]);
    } else {
        eprintln!("screens: ⌘H over a note fell through to the app menu");
    }
}

/// Insights badges, the changelog tab, the trial reminder and the timeline
/// revealing the opened note.
fn polish(
    cx: &mut HeadlessAppContext,
    window: WindowHandle<ApplicationView>,
    out: &std::path::Path,
) {
    let draw = |cx: &mut HeadlessAppContext| {
        let window: AnyWindowHandle = window.into();
        cx.update_window(window, |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
        settle(cx);
    };
    open(cx, window, Route::Settings("insights".into()));
    pointer(cx, window, 600., 400.);
    input(
        cx,
        window,
        [PlatformInput::Scroll(ScrollEvent {
            position: point(px(600.), px(400.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(-1400.))),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Moved,
            source: ScrollSource::Pointer,
        })],
    );
    capture(cx, window, out, "settings-insights-badges");
    let badge = std::env::var("TAKEAWAY_SCREENS_BADGE")
        .ok()
        .and_then(|at| {
            at.split_once(',')
                .map(|(x, y)| (x.parse().unwrap(), y.parse().unwrap()))
        })
        .unwrap_or((470., 300.));
    click(cx, window, badge.0, badge.1);
    capture(cx, window, out, "badge-dialog");
    type_text(cx, window, &["escape"]);
    open(cx, window, Route::Changelog);
    capture(cx, window, out, "changelog");
    open(cx, window, Route::Empty);
    // Home's list scrolled away from the top, then a recent note opens and is in view back
    // on Home.
    pointer(cx, window, HOME_ROW_X, 600.);
    scroll(cx, window, -2000.);
    open(cx, window, Route::Session(SessionId("s-sync".into())));
    draw(cx);
    open(cx, window, Route::Empty);
    draw(cx);
    capture(cx, window, out, "timeline-reveal");
}

struct Apps(Vec<&'static str>);

impl desktop_gpui::product::local::imports::InstalledApps for Apps {
    fn list(
        &self,
    ) -> desktop_runtime::Result<Vec<desktop_gpui::product::local::imports::InstalledApp>> {
        Ok(self
            .0
            .iter()
            .map(|name| desktop_gpui::product::local::imports::InstalledApp {
                id: (*name).into(),
                name: (*name).into(),
            })
            .collect())
    }
}

struct Github;

impl desktop_gpui::workspace::task::Github for Github {
    fn get(
        &self,
        path: String,
    ) -> futures::future::BoxFuture<'static, desktop_runtime::Result<serde_json::Value>> {
        let value = match path.as_str() {
            "/repos/acme/app/issues/42" => serde_json::json!({
                "title": "Calendar sync drops recurring events", "number": 42, "state": "open",
                "user": {"login": "maya"}, "created_at": "2026-11-02T10:00:00Z", "comments": 2,
                "labels": [{"name": "bug", "color": "d73a4a"}, {"name": "calendar", "color": "0e8a16"}],
                "assignees": [{"login": "jordan"}],
                "body": "Recurring events disappear after the second sync.\n\n- Happens on every account\n- Started after 0.1.1",
                "pull_request": null,
            }),
            "/repos/acme/app/issues/42/comments" => serde_json::json!([
                {"user": {"login": "jordan"}, "created_at": "2026-11-03T08:30:00Z", "body": "I can reproduce this with a weekly series."},
                {"user": {"login": "maya"}, "created_at": "2026-11-04T16:10:00Z", "body": "Fix is in #43."},
            ]),
            "/repos/acme/app/issues/43" => serde_json::json!({
                "title": "Keep recurrence rules when syncing", "number": 43, "state": "closed",
                "user": {"login": "maya"}, "created_at": "2026-11-04T15:00:00Z", "comments": 0,
                "labels": [], "assignees": [], "body": null,
                "pull_request": {"merged_at": "2026-11-05T09:00:00Z"},
            }),
            "/repos/acme/app/issues/43/comments" => serde_json::json!([]),
            _ => {
                return Box::pin(async {
                    Err(ServiceError::Failed(
                        "GitHub API returned 404 Not Found".into(),
                    ))
                });
            }
        };
        Box::pin(async move { Ok(value) })
    }
}

/// Imports with detected assistants, the Ticket page and a Task tab, all against fixtures.
fn imports_and_ticket(
    cx: &mut HeadlessAppContext,
    window: WindowHandle<ApplicationView>,
    out: &std::path::Path,
) {
    use desktop_gpui::product::local::imports;
    cx.update(|cx| {
        cx.set_global(imports::InstalledAppsOverride(Arc::new(Apps(vec![
            "zoom.us",
            "Microsoft Teams",
            "Slack",
        ]))));
    });
    open(cx, window, Route::Settings("app".into()));
    open(cx, window, Route::Settings("imports".into()));
    capture(cx, window, out, "settings-imports-detected");
    click(cx, window, 300., 126.);
    capture(cx, window, out, "settings-imports-expanded");
    open(cx, window, Route::Settings("todo".into()));
    capture(cx, window, out, "settings-ticket");
    click(cx, window, 300., 108.);
    capture(cx, window, out, "settings-ticket-github");
    open(
        cx,
        window,
        Route::Task("github_issue:acme/app#42 github_pr:acme/app#43".into()),
    );
    capture(cx, window, out, "task");
}

/// The month grid's cell for `day`, top-left in window pixels (Sunday-first, as captured).
fn calendar_cell(day: chrono::NaiveDate) -> Option<(f32, f32)> {
    use chrono::Datelike;
    let today = chrono::Local::now().date_naive();
    let days = desktop_gpui::workspace::calendar::month_days(today.with_day(1)?, 0);
    let index = days.iter().position(|candidate| *candidate == day)?;
    let width = (WINDOW.0 - CALENDAR_LEFT) / 7.;
    let height = (WINDOW.1 - CALENDAR_TOP) / (days.len() / 7) as f32;
    Some((
        CALENDAR_LEFT + width * (index % 7) as f32,
        CALENDAR_TOP + height * (index / 7) as f32,
    ))
}

const CALENDAR_LEFT: f32 = 249.;
const CALENDAR_TOP: f32 = 89.;

/// Where an anchored popover of `size` lands for a chip whose top-left is `chip`: below it,
/// moved back inside the window's 16px margin.
fn popover_origin(chip: (f32, f32), size: (f32, f32)) -> (f32, f32) {
    (
        chip.0.min(WINDOW.0 - 16. - size.0),
        (chip.1 + 19.).min(WINDOW.1 - 16. - size.1),
    )
}

/// The event popover, its folder picker, the auto-add prompt it leads to, the manage view,
/// Escape, and a note's right-click menu.
fn calendar_depth(
    cx: &mut HeadlessAppContext,
    window: WindowHandle<ApplicationView>,
    out: &std::path::Path,
) {
    let today = chrono::Local::now().date_naive();
    // The seed places next week's critique at 06:00 UTC, seven UTC days from now.
    let critique = (chrono::Utc::now().date_naive() + chrono::Days::new(7))
        .and_hms_opt(6, 0, 0)
        .unwrap()
        .and_utc()
        .with_timezone(&chrono::Local)
        .date_naive();
    let Some(cell) = calendar_cell(critique) else {
        return;
    };
    open(cx, window, Route::Calendar);
    let chip = (cell.0 + 6., cell.1 + 38.);
    click(cx, window, chip.0 + 40., chip.1 + 7.);
    capture(cx, window, out, "calendar-event-popover");
    let main = popover_origin(chip, (320., 197.));
    click(cx, window, main.0 + 160., main.1 + 117.);
    type_text(cx, window, &["R", "e", "s", "e", "a", "r", "c", "h"]);
    capture(cx, window, out, "calendar-folder-picker");
    let picker = popover_origin(chip, (320., 163.));
    click(cx, window, picker.0 + 160., picker.1 + 98.);
    capture(cx, window, out, "calendar-auto-add");
    let prompt = popover_origin(chip, (320., 156.));
    click(cx, window, prompt.0 + 88., prompt.1 + 120.);
    click(cx, window, main.0 + 160., main.1 + 117.);
    capture(cx, window, out, "calendar-manage");
    // The calendar takes the keys back when the folder picker closes, so Escape closes the popover.
    type_text(cx, window, &["escape"]);
    capture(cx, window, out, "calendar-escape");
    if let Some(cell) = calendar_cell(today) {
        right_click(cx, window, cell.0 + 46., cell.1 + 45.5 + 2. * 17.);
        capture(cx, window, out, "calendar-note-menu");
        type_text(cx, window, &["escape"]);
    }
}

fn right_click(cx: &mut HeadlessAppContext, window: WindowHandle<ApplicationView>, x: f32, y: f32) {
    let position = point(px(x), px(y));
    input(
        cx,
        window,
        [
            PlatformInput::MouseMove(MouseMoveEvent {
                position,
                pressed_button: None,
                modifiers: Modifiers::default(),
            }),
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Right,
                position,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Right,
                position,
                modifiers: Modifiers::default(),
                click_count: 1,
            }),
        ],
    );
}

/// The live note's stop control on hover, in Home's list.
fn timeline_details(
    cx: &mut HeadlessAppContext,
    window: WindowHandle<ApplicationView>,
    out: &std::path::Path,
) {
    open(cx, window, Route::Empty);
    scroll(cx, window, 5000.);
    let mut live = recording(SessionId("s-standup".into()), SessionMode::Active);
    live.amplitude = 0.35;
    set_live(cx, Some(live));
    pointer(cx, window, HOME_ROW_X, HOME_STANDUP);
    capture(cx, window, out, "timeline-live-hover");
    set_live(cx, None);
}

/// The note's summary states, memo templates and transcript editing (`120-editor.sql`).
fn note_depth(
    cx: &mut HeadlessAppContext,
    window: WindowHandle<ApplicationView>,
    out: &std::path::Path,
) {
    // The active summary tab opens the template picker.
    open(cx, window, Route::Session(SessionId("s-critique".into())));
    click(cx, window, 341., 23.);
    capture(cx, window, out, "summary-picker");
    type_text(cx, window, &["escape"]);
    // A transcript without a summary offers to generate one.
    open(cx, window, Route::Session(SessionId("s-vendor".into())));
    capture(cx, window, out, "summary-generate");
    // Its transcript scrolls; the active Transcript tab toggles editing, and a speaker label
    // opens the speaker picker.
    click(cx, window, TRANSCRIPT_TAB_AFTER.0, TRANSCRIPT_TAB_AFTER.1);
    capture(cx, window, out, "transcript-vendor");
    click(cx, window, TRANSCRIPT_TAB_AFTER.0, TRANSCRIPT_TAB_AFTER.1);
    capture(cx, window, out, "transcript-edit");
    click(cx, window, 327., 128.);
    capture(cx, window, out, "transcript-speaker");
    type_text(cx, window, &["escape"]);
    click(cx, window, TRANSCRIPT_TAB_AFTER.0, TRANSCRIPT_TAB_AFTER.1);
    // A note without a memo document: the empty editor with suggested templates.
    open(cx, window, Route::Session(SessionId("s-intro".into())));
    capture(cx, window, out, "memo-templates");
}

/// Billing and Developers in a window under 860 px, where the usage bar and the agent cards
/// stack into one column.
fn settings_narrow(
    cx: &mut HeadlessAppContext,
    window: WindowHandle<ApplicationView>,
    out: &std::path::Path,
) {
    let resize = |cx: &mut HeadlessAppContext, width: f32| {
        cx.update_window(window.into(), |_, window, cx| {
            window.resize(size(px(width), px(WINDOW.1)));
            window.bounds_changed(cx);
        })
        .unwrap();
        settle(cx);
    };
    resize(cx, 700.);
    open(cx, window, Route::Settings("billing".into()));
    capture(cx, window, out, "narrow-settings-billing");
    open(cx, window, Route::Settings("developers".into()));
    capture(cx, window, out, "narrow-settings-developers");
    resize(cx, WINDOW.0);
    // Reopens the sidebar the narrow window collapsed.
    click(cx, window, 94., 28.);
}

/// The memo's templates in a narrow window: short titles still show in full, and a long one
/// ends in an ellipsis. Late, because the narrow window collapses the sidebar.
fn memo_templates_narrow(
    cx: &mut HeadlessAppContext,
    window: WindowHandle<ApplicationView>,
    runtime: &RuntimeHandle,
    out: &std::path::Path,
) {
    let resize = |cx: &mut HeadlessAppContext, width: f32| {
        cx.update_window(window.into(), |_, window, cx| {
            window.resize(size(px(width), px(WINDOW.1)));
            window.bounds_changed(cx);
        })
        .unwrap();
        settle(cx);
    };
    open(cx, window, Route::Session(SessionId("s-intro".into())));
    resize(cx, 420.);
    capture(cx, window, out, "memo-templates-narrow");
    sql(
        runtime,
        "UPDATE templates SET title = 'Weekly team sync with design, research, platform and customer success' WHERE id = 't-1-sync'",
    );
    settle(cx);
    capture(cx, window, out, "memo-templates-narrow-long");
    sql(
        runtime,
        "UPDATE templates SET title = 'Weekly team sync' WHERE id = 't-1-sync'",
    );
    resize(cx, WINDOW.0);
    // Reopens the sidebar the narrow window collapsed.
    click(cx, window, 94., 28.);
}

/// The note header's folder picker, Meeting info, Export modal and the summary tab's menu.
fn note_header(
    cx: &mut HeadlessAppContext,
    window: WindowHandle<ApplicationView>,
    out: &std::path::Path,
) {
    open(cx, window, Route::Session(SessionId("s-sync".into())));
    click(cx, window, 347., 23.);
    capture(cx, window, out, "folder-picker");
    type_text(cx, window, &["n", "e", "w"]);
    capture(cx, window, out, "folder-picker-create");
    type_text(cx, window, &["escape"]);
    // The more menu's Meeting info submenu: the date and participants of a note without an event.
    click(cx, window, NOTE_MORE.0, NOTE_MORE.1);
    click(cx, window, 930., 65.);
    capture(cx, window, out, "meeting-info");
    click(cx, window, 738., 140.);
    type_text(cx, window, &["p", "r"]);
    capture(cx, window, out, "meeting-info-search");
    type_text(cx, window, &["escape", "escape"]);
    // A calendar event's details with its Join link.
    open(cx, window, Route::Session(SessionId("s-hiring".into())));
    click(cx, window, NOTE_MORE.0, NOTE_MORE.1);
    click(cx, window, 930., 65.);
    capture(cx, window, out, "meeting-info-event");
    type_text(cx, window, &["escape"]);
    open(cx, window, Route::Session(SessionId("s-sync".into())));
    click(cx, window, NOTE_MORE.0, NOTE_MORE.1);
    click(cx, window, 930., 179.);
    capture(cx, window, out, "export-modal");
    type_text(cx, window, &["escape"]);
    // The active summary tab's right-click menu.
    open(cx, window, Route::Session(SessionId("s-critique".into())));
    right_click(cx, window, 341., 23.);
    capture(cx, window, out, "summary-tab-menu");
    click(cx, window, 700., 400.);
}

/// Account and plan states, seeded through the app-wide account value.
fn account_states(
    cx: &mut HeadlessAppContext,
    window: WindowHandle<ApplicationView>,
    out: &std::path::Path,
) {
    use desktop_gpui::product::account::{self, Account, Claims, User};
    let now = account::now();
    let day = 86_400;
    let signed_in = |claims: Claims| Account {
        user: Some(User {
            id: "7f1c2a9e-3b4d-4e5f-8a6b-9c0d1e2f3a4b".into(),
            email: Some("alex@example.com".into()),
            created_at: None,
        }),
        claims: Some(claims),
        stored_sign_in: true,
    };
    let allowance = |left: f64| [("transcribe_seconds".to_owned(), left)].into();
    // The trial was used, so Billing offers checkout.
    let free = signed_in(Claims {
        plan: "none".into(),
        status: "none".into(),
        trial_available: Some(false),
        ..Claims::default()
    });
    // The real monthly allowances: 30 hours for the trial, 15 for Light, 35 a seat for Teams.
    let trial = signed_in(Claims {
        plan: "trial".into(),
        status: "trialing".into(),
        limits: allowance(108_000.),
        remaining: allowance(81_000.),
        period_end: Some(now + 5 * day - 60),
        trial_available: Some(false),
        team_id: None,
        tier: None,
    });
    let paid = signed_in(Claims {
        plan: "light".into(),
        status: "active".into(),
        limits: allowance(54_000.),
        remaining: allowance(32_400.),
        period_end: Some(now + 20 * day),
        trial_available: Some(false),
        team_id: None,
        tier: None,
    });
    let teams = signed_in(Claims {
        plan: "teams".into(),
        limits: allowance(126_000.),
        remaining: allowance(90_000.),
        team_id: Some("team-1".into()),
        ..paid.claims.clone().unwrap()
    });
    let past_due = signed_in(Claims {
        status: "past_due".into(),
        ..paid.claims.clone().unwrap()
    });
    let canceled = signed_in(Claims {
        status: "canceled".into(),
        ..paid.claims.clone().unwrap()
    });
    for (name, state, page) in [
        ("account-signed-in", free.clone(), "account"),
        ("billing-free", free.clone(), "billing"),
        ("dictation-free", free.clone(), "dictation"),
        ("billing-trial", trial.clone(), "billing"),
        ("billing-paid", paid.clone(), "billing"),
        ("billing-past-due", past_due, "billing"),
        ("billing-canceled", canceled, "billing"),
        ("billing-teams", teams, "billing"),
        ("dictation-paid", paid.clone(), "dictation"),
        ("meetings-paid", paid.clone(), "meetings"),
    ] {
        cx.update(|cx| account::set(state, cx));
        open(cx, window, Route::Settings(page.into()));
        // A new trial opens the app-wide trial dialogs: started, then the payment reminder.
        if name == "billing-trial" {
            capture(cx, window, out, "trial-started");
            click(cx, window, 540., 431.);
            capture(cx, window, out, "trial-reminder");
            click(cx, window, 468., 431.);
        }
        capture(cx, window, out, &format!("settings-{name}"));
    }
    // The sidebar's trial card, then every upgrade button while checkout opens.
    cx.update(|cx| account::set(trial, cx));
    settle(cx);
    // The backdrop closes each queued trial dialog; the corner is empty without one.
    for _ in 0..3 {
        click(cx, window, 1000., 700.);
    }
    open(cx, window, Route::Empty);
    capture(cx, window, out, "sidebar-trial");
    let (opened, opening) = futures::channel::oneshot::channel::<()>();
    cx.update(|cx| account::track_opening(opening, cx, |_, _| {}));
    capture(cx, window, out, "sidebar-trial-opening");
    open(cx, window, Route::Settings("billing".into()));
    capture(cx, window, out, "settings-billing-trial-opening");
    drop(opened);
    settle(cx);
    // Checkout finished: the same open window picks up the paid plan, and the trial card goes.
    cx.update(|cx| account::set(paid, cx));
    open(cx, window, Route::Empty);
    capture(cx, window, out, "sidebar-paid-after-checkout");
    // Recording a dictation shortcut.
    open(cx, window, Route::Settings("dictation".into()));
    click(cx, window, 986., 156.);
    capture(cx, window, out, "settings-dictation-recording");
    type_text(cx, window, &["escape"]);
    cx.update(|cx| account::set(free, cx));
    open(cx, window, Route::Settings("account".into()));
    click(cx, window, 1013., 108.);
    capture(cx, window, out, "settings-account-sign-out");
    click(cx, window, 468., 399.);
    // A small trial out of hours: the used-up dialog over Home, and the sidebar's card. Another
    // user, since the first already saw that dialog.
    let mut used_up = signed_in(Claims {
        plan: "trial".into(),
        status: "trialing".into(),
        limits: allowance(18_000.),
        remaining: allowance(0.),
        period_end: Some(now + 11 * day),
        trial_available: Some(false),
        team_id: None,
        tier: Some(account::TrialTier {
            tier: "small".into(),
            grow_url: None,
            why: None,
        }),
    });
    used_up.user.as_mut().unwrap().id = "2b8e4c1d-6f7a-4b9c-8d0e-1f2a3b4c5d6e".into();
    click(cx, window, 94., 28.);
    open(cx, window, Route::Empty);
    cx.update(|cx| account::set(used_up, cx));
    settle(cx);
    capture(cx, window, out, "trial-used-up");
    click(cx, window, 1070., 710.);
    cx.update(|cx| account::set(Account::default(), cx));
}

/// The trial screens from Platform's staging allowance JSON of 13 Dec, read by the app's own
/// parser; the grow link's host is a placeholder.
fn trials(
    cx: &mut HeadlessAppContext,
    window: WindowHandle<ApplicationView>,
    out: &std::path::Path,
) {
    use desktop_gpui::product::{
        account::{self, Required},
        onboarding::{Access, OnboardingPreview, State, Step, TrialPhase},
        platform::Allowance,
    };
    const FULL: &str = r#"{"plan":"trial","status":"trialing","period":{"start":"2026-12-13T16:22:56.174Z","end":"2026-12-27T16:22:56.174Z"},"limits":{"transcribe_seconds":108000,"ai_tokens":1000000},"used":{"transcribe_seconds":0,"ai_tokens":0},"remaining":{"transcribe_seconds":108000,"ai_tokens":1000000},"trialAvailable":false,"trial":{"tier":"full"}}"#;
    const SMALL: &str = r#"{"plan":"trial","status":"trialing","period":{"start":"2026-12-13T16:23:07.674Z","end":"2026-12-27T16:23:07.674Z"},"limits":{"transcribe_seconds":18000,"ai_tokens":1000000},"used":{"transcribe_seconds":0,"ai_tokens":0},"remaining":{"transcribe_seconds":18000,"ai_tokens":1000000},"trialAvailable":false,"trial":{"tier":"small","growUrl":"https://account.example.com/account/work-email?app=takeaway"}}"#;
    const DISPOSABLE: &str = r#"{"plan":"none","status":"none","period":{"start":"2026-12-01T00:00:00.000Z","end":"2027-01-01T00:00:00.000Z"},"limits":{"transcribe_seconds":0,"ai_tokens":0},"used":{"transcribe_seconds":0,"ai_tokens":0},"remaining":{"transcribe_seconds":0,"ai_tokens":0},"trialAvailable":false,"trial":{"tier":"none","why":"disposable"}}"#;
    const USED: &str = r#"{"plan":"none","status":"none","period":{"start":"2026-12-01T00:00:00.000Z","end":"2027-01-01T00:00:00.000Z"},"limits":{"transcribe_seconds":0,"ai_tokens":0},"used":{"transcribe_seconds":0,"ai_tokens":0},"remaining":{"transcribe_seconds":0,"ai_tokens":0},"trialAvailable":false,"trial":{"tier":"none","why":"used"}}"#;
    // The small trial with its five hours spent; the matrix has no spent case.
    const USED_UP: &str = r#"{"plan":"trial","status":"trialing","period":{"start":"2026-12-13T16:23:07.674Z","end":"2026-12-27T16:23:07.674Z"},"limits":{"transcribe_seconds":18000,"ai_tokens":1000000},"used":{"transcribe_seconds":18000,"ai_tokens":0},"remaining":{"transcribe_seconds":0,"ai_tokens":1000000},"trialAvailable":false,"trial":{"tier":"small","growUrl":"https://account.example.com/account/work-email?app=takeaway"}}"#;
    // admitWork's refusal while the day's trial pool is spent.
    const PAUSED: &str = r#"{"ok":false,"reason":"trial_paused"}"#;
    let account = |json: &str| {
        serde_json::from_str::<Allowance>(json).unwrap().account(
            "7f1c2a9e-3b4d-4e5f-8a6b-9c0d1e2f3a4b",
            Some("alex@example.com"),
        )
    };
    open(cx, window, Route::Empty);
    cx.update(|cx| account::set(account(USED_UP), cx));
    settle(cx);
    capture(cx, window, out, "71-trial-used-up-paper");
    // The backdrop closes it.
    click(cx, window, 20., 700.);
    let message = account::limit_message(PAUSED).unwrap();
    cx.update(|cx| {
        window
            .update(cx, |root, _, cx| root.status(&message, cx))
            .unwrap()
    });
    pointer(cx, window, 300., 300.);
    capture(cx, window, out, "75-trial-paused-paper");
    // Still signed in, so the account step isn't gated to sign-in alone.
    cx.update(|cx| desktop_gpui::application::toasts::dismiss(&message, cx));
    // Last: the window keeps drawing onboarding after its preview ends.
    cx.update(|cx| cx.set_global(Required));
    let signed_in = State {
        microphone: Access::Authorized,
        system_audio: Access::Authorized,
        accessibility: Access::Authorized,
        enabled_calendars: 1,
        signed_in: true,
        ..State::default()
    };
    for (name, json) in [
        ("70-trial-personal-onboarding-paper", SMALL),
        ("72-trial-disposable-paper", DISPOSABLE),
        ("73-trial-used-paper", USED),
        ("74-trial-full-paper", FULL),
    ] {
        let state = State {
            trial: Some(TrialPhase::of(&account(json), account::now())),
            ..signed_in.clone()
        };
        cx.update(|cx| {
            cx.set_global(OnboardingPreview {
                step: Some(Step::Login),
                state,
            })
        });
        // Opened once the preview is set, so the step shows it.
        open(cx, window, Route::Onboarding);
        // Drawn once first, so the step's painting has loaded by the capture.
        pointer(cx, window, 905., 595.);
        settle(cx);
        capture(cx, window, out, name);
    }
    cx.update(|cx| {
        cx.remove_global::<OnboardingPreview>();
        cx.remove_global::<Required>();
    });
}

/// Settings › Developers over a temporary home: the installed CLI, the skill menu and a new
/// webhook.
fn developers(
    cx: &mut HeadlessAppContext,
    window: WindowHandle<ApplicationView>,
    runtime: &RuntimeHandle,
    out: &std::path::Path,
) {
    use desktop_gpui::product::local::{developers::DeveloperTools, developers_view::Developers};
    let home = tempfile::tempdir().unwrap();
    let bundled = home.path().join("resources/takeaway");
    std::fs::create_dir_all(bundled.parent().unwrap()).unwrap();
    std::fs::write(&bundled, b"fixture-cli").unwrap();
    std::fs::create_dir_all(home.path().join(".claude")).unwrap();
    std::fs::create_dir_all(home.path().join(".codex/skills/takeaway")).unwrap();
    std::fs::write(home.path().join(".codex/skills/takeaway/SKILL.md"), "skill").unwrap();
    let tools = DeveloperTools {
        bundled_cli: bundled,
        home: home.path().into(),
        command_name: "takeaway",
        version: "0.1.0",
    };
    tools.install_cli().unwrap();
    cx.update(|cx| {
        cx.set_global(Developers {
            runtime: runtime.clone(),
            tools,
        })
    });
    open(cx, window, Route::Settings("developers".into()));
    capture(cx, window, out, "developers-installed");
    // The skill menu became one Connect per agent: Codex, whose skill the fixture installed.
    click(cx, window, 1020., 236.);
    capture(cx, window, out, "developers-skill-menu");
    click(cx, window, 453., 598.);
    type_text(
        cx,
        window,
        &[
            "h", "t", "t", "p", "s", ":", "/", "/", "h", "o", "o", "k", "s", ".", "t", "e", "s",
            "t",
        ],
    );
    click(cx, window, 705., 596.);
    capture(cx, window, out, "developers-webhook");
}

/// The live meeting, its floating bar and the note after recording. Live states come from the
/// same `LiveState` the capture poll feeds; no microphone or provider is involved.
fn meeting(
    cx: &mut HeadlessAppContext,
    window: WindowHandle<ApplicationView>,
    profile: &std::path::Path,
    out: &std::path::Path,
) {
    let audio = profile.join("vault/sessions/s-retro");
    std::fs::create_dir_all(&audio).unwrap();
    std::fs::write(audio.join("audio.wav"), wav(60)).unwrap();
    open(cx, window, Route::Session(SessionId("s-retro".into())));
    capture(cx, window, out, "meeting-after");
    click(cx, window, TRANSCRIPT_TAB_AFTER.0, TRANSCRIPT_TAB_AFTER.1);
    capture(cx, window, out, "meeting-after-transcript");

    let standup = SessionId("s-standup".into());
    let mut live = recording(standup.clone(), SessionMode::Active);
    live.amplitude = 0.35;
    set_live(cx, Some(live.clone()));
    open(cx, window, Route::Session(standup.clone()));
    capture(cx, window, out, "meeting-live-memos");
    click(cx, window, TRANSCRIPT_TAB_LIVE.0, TRANSCRIPT_TAB_LIVE.1);
    capture(cx, window, out, "meeting-listening");
    floating(cx, out, "floating-compact", false);
    floating(cx, out, "floating-hover", true);

    let mut warning = live.clone();
    warning.warning = Some("Microphone unavailable. System audio continues".into());
    set_live(cx, Some(warning));
    floating(cx, out, "floating-warning", false);

    let mut paused = live.clone();
    paused.paused = true;
    set_live(cx, Some(paused));
    floating(cx, out, "floating-paused", false);

    set_live(cx, Some(live));
    capture(cx, window, out, "meeting-batch");
    floating(cx, out, "floating-batch", false);

    set_live(
        cx,
        Some(recording(standup.clone(), SessionMode::Finalizing)),
    );
    capture(cx, window, out, "meeting-finalizing");
    set_live(cx, None);
    capture(cx, window, out, "meeting-stopped");
}

/// Transcript and audio file flows: saved audio without a transcript, a running and a failed
/// re-transcription (with fake providers), the note menu's recording rows, the Transcript tab
/// and timeline menus, segment selection, and the audio drop overlay.
fn transcript_files(
    cx: &mut HeadlessAppContext,
    window: WindowHandle<ApplicationView>,
    profile: &std::path::Path,
    out: &std::path::Path,
) {
    let audio = profile.join("vault/sessions/s-voice-memo");
    std::fs::create_dir_all(&audio).unwrap();
    std::fs::write(audio.join("audio.wav"), wav(20)).unwrap();
    open(cx, window, Route::Session(SessionId("s-voice-memo".into())));
    click(cx, window, TRANSCRIPT_TAB_LIVE.0, TRANSCRIPT_TAB_LIVE.1);
    capture(cx, window, out, "transcript-audio-empty");
    click(cx, window, NOTE_MORE.0, NOTE_MORE.1);
    capture(cx, window, out, "note-menu-audio");
    type_text(cx, window, &["escape"]);

    let waiting: Transcriber = Arc::new(
        |_: SessionId,
         _: PathBuf,
         progress: Progress,
         _: Warn,
         cancellation: CancellationToken|
         -> Pending {
            Box::pin(async move {
                progress(0.42);
                cancellation.cancelled().await;
                Err(ServiceError::Cancelled)
            })
        },
    );
    cx.update(|cx| cx.set_global(TranscriberGlobal(waiting)));
    click(cx, window, RETRANSCRIBE.0, RETRANSCRIBE.1);
    capture(cx, window, out, "transcript-batching");
    click(cx, window, STOP_TRANSCRIPTION.0, STOP_TRANSCRIPTION.1);
    let failing: Transcriber = Arc::new(
        |_: SessionId, _: PathBuf, _: Progress, _: Warn, _: CancellationToken| -> Pending {
            Box::pin(async {
                Err(ServiceError::Failed(
                    "Deepgram rejected the API key (401).".into(),
                ))
            })
        },
    );
    cx.update(|cx| cx.set_global(TranscriberGlobal(failing)));
    click(cx, window, RETRANSCRIBE.0, RETRANSCRIBE.1);
    capture(cx, window, out, "transcript-failed");

    open(
        cx,
        window,
        Route::Session(SessionId("s-blank-upload".into())),
    );
    click(cx, window, NOTE_MORE.0, NOTE_MORE.1);
    capture(cx, window, out, "note-menu-upload");
    type_text(cx, window, &["escape"]);
    // One audio file dragged over the memo shows the drop overlay; it leaves without dropping.
    let position = point(px(600.), px(300.));
    let paths = gpui::ExternalPaths(vec![profile.join("Interview.m4a")].into());
    input(
        cx,
        window,
        [
            PlatformInput::FileDrop(gpui::FileDropEvent::Entered { position, paths }),
            PlatformInput::FileDrop(gpui::FileDropEvent::Pending { position }),
        ],
    );
    capture(cx, window, out, "note-audio-drop");
    input(
        cx,
        window,
        [PlatformInput::FileDrop(gpui::FileDropEvent::Exited)],
    );

    open(cx, window, Route::Session(SessionId("s-retro".into())));
    click(cx, window, TRANSCRIPT_TAB_AFTER.0, TRANSCRIPT_TAB_AFTER.1);
    right_click(cx, window, TRANSCRIPT_TAB_AFTER.0, TRANSCRIPT_TAB_AFTER.1);
    capture(cx, window, out, "transcript-tab-menu");
    right_click(cx, window, 900., 133.);
    capture(cx, window, out, "timeline-menu");
    click(cx, window, 600., 400.);
    // In edit mode a click selects the second segment; ⌘⇧↓ extends to the last one.
    click(cx, window, TRANSCRIPT_TAB_AFTER.0, TRANSCRIPT_TAB_AFTER.1);
    click(cx, window, 301., 250.);
    type_text(cx, window, &["cmd-shift-down"]);
    capture(cx, window, out, "transcript-selection");
    type_text(cx, window, &["escape"]);
    click(cx, window, TRANSCRIPT_TAB_AFTER.0, TRANSCRIPT_TAB_AFTER.1);
    coming::capture_rest(cx, window, profile, out);
}

type Pending = futures::future::BoxFuture<'static, desktop_runtime::Result<Transcription>>;

/// The empty transcript's Re-transcribe and the batching screen's Stop transcription.
const RETRANSCRIBE: (f32, f32) = (609., 514.);
const STOP_TRANSCRIPTION: (f32, f32) = (672., 514.);

/// The note views by window position, for a finished meeting (Summary, Clean copy, Full
/// transcript, My notes) and a live one (Clean copy, Full transcript, My notes).
const CLEAN_COPY_TAB: (f32, f32) = (434., 23.);
const TRANSCRIPT_TAB_AFTER: (f32, f32) = (530., 23.);
const MEMOS_TAB_AFTER: (f32, f32) = (620., 23.);
const TRANSCRIPT_TAB_LIVE: (f32, f32) = (437., 23.);
/// The note header's more button.
const NOTE_MORE: (f32, f32) = (1042., 23.);
/// Home, with the setup notice and three Coming up rows above the list: the sort button,
/// a point inside the list's rows, and the rows of "Design standup" and "Welcome to Takeaway"
/// with the list at its top (Today's first two notes).
const HOME_SORT: (f32, f32) = (432., 390.);
const HOME_ROW_X: f32 = 760.;
const HOME_STANDUP: f32 = 460.;
const HOME_WELCOME: f32 = 515.;

/// A meeting as users see it: recorded now, transcribed after it ends.
fn recording(session: SessionId, mode: SessionMode) -> LiveMeeting {
    LiveMeeting::new(session, mode)
}

fn set_live(cx: &mut HeadlessAppContext, live: Option<LiveMeeting>) {
    cx.update(|cx| {
        LiveState::global(cx)
            .unwrap()
            .update(cx, |state, cx| state.set(live, cx))
    });
    settle(cx);
}

/// Captures the floating bar in its own headless window sized like the panel. The application
/// must already show its bar for the live meeting; headless windows cannot resize their layout
/// viewport, so each state gets a window of its exact size. `hover` places the pointer on the
/// bar, otherwise it sits outside.
fn floating(cx: &mut HeadlessAppContext, out: &std::path::Path, name: &str, hover: bool) {
    assert!(
        cx.update(|cx| cx
            .windows()
            .into_iter()
            .any(|window| window.downcast::<FloatingBar>().is_some())),
        "the application shows a floating bar while listening"
    );
    let live = cx.update(|cx| LiveState::global(cx).unwrap());
    let size = container_size(false, false);
    let bar = cx
        .open_window(size, move |_, cx| cx.new(|cx| FloatingBar::new(live, cx)))
        .unwrap();
    settle(cx);
    let window: AnyWindowHandle = bar.into();
    let position = if hover {
        point(size.width / 2., size.height - px(10.))
    } else {
        point(px(-20.), px(-20.))
    };
    cx.update_window(window, |_, window, cx| {
        window.draw(cx).clear(cx);
        window.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position,
                pressed_button: None,
                modifiers: Modifiers::default(),
            }),
            cx,
        );
    })
    .unwrap();
    settle(cx);
    cx.update_window(window, |_, window, cx| window.draw(cx).clear(cx))
        .unwrap();
    let image = cx.capture_screenshot(window).unwrap();
    let path = out.join(format!("{name}.png"));
    image.save(&path).unwrap();
    println!("{}", path.display());
    cx.update_window(window, |_, window, _| window.remove_window())
        .unwrap();
}

/// The dictation panel (the floating bar in dictation mode) in each of its states,
/// rendered from the same panel state the dictation host publishes; nothing records.
fn dictation(cx: &mut HeadlessAppContext, out: &std::path::Path) {
    use desktop_gpui::dictation::{
        controller::Phase,
        overlay::{self, DictationBar, Panel},
    };
    let listening = Panel {
        owner: "system-dictation:screens".into(),
        phase: Phase::Recording,
        amplitude: 0.45,
        microphone: "Default microphone".into(),
        preview_enabled: true,
        ..Panel::default()
    };
    let words = Panel {
        text: "Let's move the launch review to Thursday so design can join, and".into(),
        partial: "send the agenda to".into(),
        expanded: true,
        ..listening.clone()
    };
    let states = [
        (
            "dictation-starting",
            Panel {
                phase: Phase::Starting,
                ..listening.clone()
            },
            false,
        ),
        ("dictation-listening", listening.clone(), false),
        ("dictation-hover", listening.clone(), true),
        (
            "dictation-finishing",
            Panel {
                phase: Phase::Transcribing,
                ..listening.clone()
            },
            false,
        ),
        (
            "dictation-preview-listening",
            Panel {
                expanded: true,
                ..listening.clone()
            },
            false,
        ),
        ("dictation-preview-words", words.clone(), false),
        (
            "dictation-preview-off",
            Panel {
                preview_enabled: false,
                expanded: true,
                ..listening.clone()
            },
            false,
        ),
        (
            "dictation-preview-unavailable",
            Panel {
                preview_unavailable: true,
                expanded: true,
                ..listening.clone()
            },
            false,
        ),
        (
            "dictation-preview-finishing",
            Panel {
                phase: Phase::Transcribing,
                ..words
            },
            false,
        ),
    ];
    for (name, panel, hover) in states {
        let size = overlay::size(panel.expanded);
        let bar = cx
            .open_window(size, move |_, cx| cx.new(|_| DictationBar::new(panel)))
            .unwrap();
        settle(cx);
        let window: AnyWindowHandle = bar.into();
        // The Done control's center when hovered, otherwise outside the panel.
        let position = if hover {
            point(px(39.), size.height - px(23.))
        } else {
            point(px(-20.), px(-20.))
        };
        cx.update_window(window, |_, window, cx| {
            window.draw(cx).clear(cx);
            window.dispatch_event(
                PlatformInput::MouseMove(MouseMoveEvent {
                    position,
                    pressed_button: None,
                    modifiers: Modifiers::default(),
                }),
                cx,
            );
        })
        .unwrap();
        settle(cx);
        cx.update_window(window, |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
        let image = cx.capture_screenshot(window).unwrap();
        let path = out.join(format!("{name}.png"));
        image.save(&path).unwrap();
        println!("{}", path.display());
        cx.update_window(window, |_, window, _| window.remove_window())
            .unwrap();
    }
}

/// A stereo 16 kHz WAV whose two channels pulse like alternating speakers.
fn wav(seconds: u32) -> Vec<u8> {
    const RATE: u32 = 16_000;
    let frames = RATE * seconds;
    let mut bytes = Vec::with_capacity(44 + frames as usize * 4);
    let data = frames * 4;
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&RATE.to_le_bytes());
    bytes.extend_from_slice(&(RATE * 4).to_le_bytes());
    bytes.extend_from_slice(&4u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data.to_le_bytes());
    for frame in 0..frames {
        let time = frame as f32 / RATE as f32;
        let tone = (time * 220. * std::f32::consts::TAU).sin();
        let envelope = |offset: f32| {
            let phase = ((time + offset) * 0.7).sin() * ((time + offset) * 2.3).sin();
            phase.max(0.)
        };
        for offset in [0., 1.9] {
            let sample = (tone * envelope(offset) * 12_000.) as i16;
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
    }
    bytes
}

/// A fresh profile opens first-run onboarding; the library captures start past it.
fn finish_onboarding(runtime: &RuntimeHandle) {
    let mut state = runtime.state();
    while !matches!(
        *state.borrow_and_update(),
        desktop_runtime::RuntimeState::Ready
    ) {
        futures::executor::block_on(state.changed()).unwrap();
    }
    let reply = runtime
        .submit(|services| async move {
            sqlx::query("INSERT INTO app_settings (id, value_json) VALUES (?, 'false')")
                .bind(desktop_gpui::product::onboarding::NEEDED_KEY)
                .execute(services.db.pool())
                .await
                .map_err(|error| ServiceError::Failed(error.to_string().into()))?;
            sqlx::query(
                "INSERT OR REPLACE INTO app_settings (id, value_json) VALUES ('ai_language', '\"en\"')",
            )
            .execute(services.db.pool())
            .await
            .map_err(|error| ServiceError::Failed(error.to_string().into()))?;
            Ok(())
        })
        .unwrap();
    futures::executor::block_on(reply.receive()).unwrap();
}

/// Each onboarding step from seeded state, so no permission, account or audio is touched. The
/// downloaded app's path first, which can't skip the account step, then a build from source's.
/// The Action items page with a few items, all done, then empty. Made-up meetings and people.
fn capture_action_items(
    cx: &mut HeadlessAppContext,
    window: WindowHandle<ApplicationView>,
    runtime: &RuntimeHandle,
    out: &std::path::Path,
) {
    sql(
        runtime,
        "INSERT INTO sessions (id, title, created_at, started_at, ended_at, folder_path) VALUES
            ('ai-launch', 'Launch review', '2026-11-17T10:00:00Z', '2026-11-17T10:00:00Z', '', ''),
            ('ai-pricing', 'Pricing sync', '2026-11-18T10:00:00Z', '2026-11-18T10:00:00Z', '', ''),
            ('ai-support', 'Support weekly', '2026-11-19T10:00:00Z', '2026-11-19T10:00:00Z', '', '')",
    );
    sql(
        runtime,
        "INSERT INTO humans (id, name) VALUES
            ('ai-riya', 'Riya'), ('ai-rahul', 'Rahul'), ('ai-meera', 'Meera')",
    );
    sql(
        runtime,
        "INSERT INTO action_items (id, session_id, source_type, source_id, text, status, assignee_human_id, updated_at) VALUES
            ('ai-1', 'ai-launch', 'session_raw_note', 'ai-launch', 'Finish the pricing page by Friday', 'todo', 'ai-riya', '2026-11-19T09:00:00Z'),
            ('ai-2', 'ai-launch', 'session_raw_note', 'ai-launch', 'Complete the homepage fix by Monday', 'todo', 'ai-rahul', '2026-11-19T08:00:00Z'),
            ('ai-3', 'ai-pricing', 'session_raw_note', 'ai-pricing', 'Send the new plan table to finance', 'todo', 'ai-meera', '2026-11-18T12:00:00Z'),
            ('ai-4', 'ai-pricing', 'session_raw_note', 'ai-pricing', 'Update the pricing FAQ', 'done', 'ai-riya', '2026-11-18T11:00:00Z'),
            ('ai-5', 'ai-support', 'session_raw_note', 'ai-support', 'Reply to the two open enterprise tickets', 'todo', 'ai-rahul', '2026-11-19T07:00:00Z')",
    );
    let show = |cx: &mut HeadlessAppContext, name: &str| {
        open(cx, window, Route::Empty);
        open(cx, window, Route::ActionItems);
        settle(cx);
        capture(cx, window, out, name);
    };
    show(cx, "action-items-few");
    sql(
        runtime,
        "UPDATE action_items SET status = 'done', updated_at = '2026-11-19T10:00:00Z'",
    );
    show(cx, "action-items-done");
    sql(
        runtime,
        "UPDATE action_items SET deleted_at = '2026-11-19T11:00:00Z'",
    );
    show(cx, "action-items-empty");
}

fn capture_onboarding(
    cx: &mut HeadlessAppContext,
    window: WindowHandle<ApplicationView>,
    out: &std::path::Path,
) {
    use desktop_gpui::product::{
        account::{NoTrial, Required},
        onboarding::{Access, OnboardingPreview, State, Step, TrialPhase},
    };
    cx.update(|cx| cx.set_global(Required));
    let fresh = State::default();
    let granted = State {
        microphone: Access::Authorized,
        system_audio: Access::Authorized,
        accessibility: Access::Authorized,
        enabled_calendars: 1,
        ..fresh.clone()
    };
    let skipped = State {
        skipped_login: true,
        ..granted.clone()
    };
    let signed_in = State {
        signed_in: true,
        ..granted.clone()
    };
    let preview = |cx: &mut HeadlessAppContext, step, state: State| {
        cx.update(|cx| {
            cx.set_global(OnboardingPreview {
                step: Some(step),
                state,
            })
        });
        // An empty corner: drawing once starts loading the step's images before the capture.
        pointer(cx, window, 905., 595.);
    };
    preview(cx, Step::Permissions, fresh.clone());
    open(cx, window, Route::Onboarding);
    pointer(cx, window, 905., 595.);
    capture(cx, window, out, "onboarding-permissions");
    preview(
        cx,
        Step::Permissions,
        State {
            microphone: Access::Authorized,
            system_audio: Access::Denied,
            ..fresh
        },
    );
    capture(cx, window, out, "onboarding-permissions-partial");
    for (name, step, state) in [
        ("onboarding-login", Step::Login, granted.clone()),
        (
            "onboarding-login-trial",
            Step::Login,
            State {
                trial: Some(TrialPhase::Started { days: Some(11) }),
                ..signed_in.clone()
            },
        ),
        (
            "onboarding-login-checkout",
            Step::Login,
            State {
                trial: Some(TrialPhase::Checkout),
                ..signed_in.clone()
            },
        ),
        (
            "onboarding-login-disposable",
            Step::Login,
            State {
                trial: Some(TrialPhase::NoTrial(NoTrial::Disposable)),
                ..signed_in.clone()
            },
        ),
        (
            "onboarding-login-used",
            Step::Login,
            State {
                trial: Some(TrialPhase::NoTrial(NoTrial::Used)),
                ..signed_in.clone()
            },
        ),
        (
            "onboarding-calendar-signed-in",
            Step::Calendar,
            signed_in.clone(),
        ),
        ("onboarding-final", Step::Final, signed_in),
    ] {
        preview(cx, step, state);
        capture(cx, window, out, name);
    }
    // The (i) beside the Google calendar line, pressed: the popover opens beside the line.
    preview(cx, Step::Login, granted.clone());
    click(cx, window, 522., 315.);
    capture(cx, window, out, "onboarding-login-info");
    click(cx, window, 522., 315.);
    cx.update(|cx| cx.remove_global::<Required>());
    for (name, step, state) in [
        ("onboarding-login-source", Step::Login, granted),
        ("onboarding-calendar", Step::Calendar, skipped.clone()),
        ("onboarding-final-source", Step::Final, skipped),
    ] {
        preview(cx, step, state);
        capture(cx, window, out, name);
    }
    cx.update(|cx| cx.remove_global::<OnboardingPreview>());
}

/// Templates and folders, by window position: list rows are 36px tall from y=110.
fn templates_and_folders(
    cx: &mut HeadlessAppContext,
    window: WindowHandle<ApplicationView>,
    out: &std::path::Path,
) {
    open(cx, window, Route::Templates);
    click(cx, window, 100., 146.);
    capture(cx, window, out, "templates-favorite");
    click(cx, window, 100., 110.);
    capture(cx, window, out, "templates-auto");
    click(cx, window, 100., 254.);
    click(cx, window, 194., 23.);
    capture(cx, window, out, "templates-sort");
    click(cx, window, 194., 23.);
    click(cx, window, 222., 23.);
    capture(cx, window, out, "templates-new");
    click(cx, window, 100., 146.);
    pointer(cx, window, 500., 200.);
    capture(cx, window, out, "templates-section-hover");
    open(cx, window, Route::Folders);
    click(cx, window, 222., 23.);
    capture(cx, window, out, "folders-new");
    click(cx, window, 10., 590.);
    click(cx, window, 100., 218.);
    capture(cx, window, out, "folders-research");
    click(cx, window, 271., 24.);
    capture(cx, window, out, "folders-picker");
    click(cx, window, 271., 24.);
    click(cx, window, 1062., 24.);
    click(cx, window, 1010., 66.);
    capture(cx, window, out, "folders-delete");
    click(cx, window, 10., 590.);
}

/// The composer, mentions, message interactions and reply states, by window position for the
/// floating panel over the empty tab.
fn chat_composer(
    cx: &mut HeadlessAppContext,
    window: WindowHandle<ApplicationView>,
    runtime: &RuntimeHandle,
    out: &std::path::Path,
) {
    // A transcription provider hides the "provider needed" toast that covers the composer.
    sql(
        runtime,
        "INSERT INTO app_settings (id, value_json) VALUES ('current_stt_provider', '\"deepgram\"'), ('current_stt_model', '\"nova-3\"')",
    );
    open(cx, window, Route::Empty);
    chat(cx, window, |chat, window, cx| {
        chat.new_chat(cx);
        chat.event(ChatEvent::Open, window, cx)
    });
    // Voice input: without a dictation service it fails as without a microphone;
    // a stand-in service shows the recording row. The app's own service is removed first, so
    // no audio device is opened and no provider is called.
    cx.update(|cx| {
        if cx.has_global::<desktop_gpui::chat::voice::Voice>() {
            cx.remove_global::<desktop_gpui::chat::voice::Voice>();
        }
    });
    click(cx, window, 963., 681.);
    capture(cx, window, out, "chat-voice-unavailable");
    cx.update(|cx| {
        cx.set_global(desktop_gpui::chat::voice::Voice(std::sync::Arc::new(
            StandInVoice,
        )))
    });
    // The toast sits over the microphone; the first click dismisses it.
    click(cx, window, 963., 681.);
    click(cx, window, 963., 681.);
    capture(cx, window, out, "chat-voice-recording");
    chat(cx, window, |chat, window, cx| {
        chat.event(ChatEvent::Close, window, cx);
        chat.event(ChatEvent::Open, window, cx)
    });
    write(cx, window, "Summarize the weekly sync");
    capture(cx, window, out, "chat-composer-typed");
    type_text(cx, window, &["shift-enter"]);
    write(cx, window, "and list the owners");
    capture(cx, window, out, "chat-composer-multiline");
    type_text(cx, window, &["cmd-a", "backspace"]);
    write(cx, window, "Prep for @");
    capture(cx, window, out, "chat-mention-empty");
    type_text(cx, window, &["enter"]);
    write(cx, window, "and @");
    type_text(cx, window, &["down", "enter"]);
    capture(cx, window, out, "chat-mention-chips");
    type_text(cx, window, &["cmd-a", "backspace"]);
    write(cx, window, "@wee");
    capture(cx, window, out, "chat-mention-search");
    type_text(cx, window, &["cmd-a", "backspace"]);
    // Files dropped on the composer become chips: an image thumbnail, then a file icon.
    let files = tempfile::tempdir().unwrap();
    let photo = files.path().join("whiteboard.png");
    image::RgbImage::from_pixel(16, 16, image::Rgb([59, 130, 246]))
        .save(&photo)
        .unwrap();
    let notes = files.path().join("Q3 planning notes and owners.pdf");
    std::fs::write(&notes, b"%PDF-1.4").unwrap();
    write(cx, window, "Review ");
    // GPUI keeps hover suppressed after typing until the pointer moves, which it does on its
    // way to the Finder window the files come from.
    pointer(cx, window, 600., 681.);
    file_drop(cx, window, (600., 681.), vec![photo, notes]);
    capture(cx, window, out, "chat-attachments");
    type_text(cx, window, &["cmd-a", "backspace"]);
    write(cx, window, "Prep for @");
    type_text(cx, window, &["enter"]);
    write(cx, window, "and @");
    type_text(cx, window, &["down", "enter"]);
    chat(cx, window, |chat, window, cx| {
        chat.event(ChatEvent::OpenRightPanel, window, cx)
    });
    capture(cx, window, out, "chat-right-typed");
    chat(cx, window, |chat, window, cx| {
        chat.composer()
            .update(cx, |composer, cx| composer.clear(cx));
        chat.select_group("g-launch".into(), cx);
        chat.event(ChatEvent::Open, window, cx)
    });
    pointer(cx, window, 455., 300.);
    capture(cx, window, out, "chat-thread-hover");
    // The table's controls after scrolling: copy, download, fullscreen.
    wheel(cx, window, (500., 300.), 134.);
    capture(cx, window, out, "chat-thread-table");
    click(cx, window, 894., 451.);
    capture(cx, window, out, "chat-table-copy");
    click(cx, window, 920., 451.);
    capture(cx, window, out, "chat-table-download");
    click(cx, window, 920., 451.);
    click(cx, window, 946., 451.);
    capture(cx, window, out, "chat-table-fullscreen");
    type_text(cx, window, &["escape"]);
    // Chat stays open for the selection, whatever else Escape reached.
    chat(cx, window, |chat, window, cx| {
        chat.event(ChatEvent::Open, window, cx)
    });
    drag(cx, window, (370., 265.), (600., 317.));
    capture(cx, window, out, "chat-selection");
    chat(cx, window, |chat, window, cx| {
        chat.select_group("g-hiring".into(), cx);
        chat.event(ChatEvent::Open, window, cx)
    });
    capture(cx, window, out, "chat-code");
    chat(cx, window, |chat, _, cx| {
        chat.preview_reply("", "", None, cx);
    });
    capture(cx, window, out, "chat-thinking");
    chat(cx, window, |chat, _, cx| {
        chat.preview_reply(
            "Checking the debrief notes for owners",
            "The debrief raised **two** questions about",
            None,
            cx,
        );
    });
    capture(cx, window, out, "chat-streaming");
    chat(cx, window, |chat, _, cx| {
        chat.preview_reply(
            "",
            "The debrief raised **two** questions about",
            Some(Ok(())),
            cx,
        );
    });
    capture(cx, window, out, "chat-stopped");
    chat(cx, window, |chat, _, cx| {
        chat.preview_reply(
            "",
            "",
            Some(Err(
                "This conversation is too long for the model. Start a new chat.".into(),
            )),
            cx,
        );
    });
    pointer(cx, window, 500., 520.);
    capture(cx, window, out, "chat-error");
    chat(cx, window, |chat, window, cx| {
        chat.new_chat(cx);
        chat.event(ChatEvent::Close, window, cx)
    });
    // A summary shown in the note adds rewrite suggestions; a live meeting swaps
    // in its own.
    open(cx, window, Route::Session(SessionId("s-critique".into())));
    chat(cx, window, |chat, window, cx| {
        chat.event(ChatEvent::Open, window, cx)
    });
    capture(cx, window, out, "chat-summary-suggestions");
    chat(cx, window, |chat, window, cx| {
        chat.event(ChatEvent::Close, window, cx)
    });
    let standup = SessionId("s-standup".into());
    set_live(cx, Some(recording(standup.clone(), SessionMode::Active)));
    open(cx, window, Route::Session(standup));
    chat(cx, window, |chat, window, cx| {
        chat.event(ChatEvent::Open, window, cx)
    });
    capture(cx, window, out, "chat-live-suggestions");
    chat(cx, window, |chat, window, cx| {
        chat.event(ChatEvent::Close, window, cx)
    });
    set_live(cx, None);
    // A provider that needs a key it does not have shows the setup prompt, not the composer.
    sql(
        runtime,
        "UPDATE app_settings SET value_json = '\"openai\"' WHERE id = 'current_llm_provider'",
    );
    open(cx, window, Route::Empty);
    chat(cx, window, |chat, window, cx| {
        chat.event(ChatEvent::Open, window, cx)
    });
    capture(cx, window, out, "chat-missing-key");
    chat(cx, window, |chat, window, cx| {
        chat.event(ChatEvent::Close, window, cx)
    });
    sql(
        runtime,
        "UPDATE app_settings SET value_json = '\"ollama\"' WHERE id = 'current_llm_provider'",
    );
    // The reveal halfway through its 180ms.
    cx.update(|cx| {
        window
            .update(cx, |root, window, cx| {
                let chat = root.workspace().read(cx).chat().clone();
                chat.update(cx, |chat, cx| chat.event(ChatEvent::Open, window, cx))
            })
            .unwrap()
    });
    cx.advance_clock(Duration::from_millis(60));
    cx.run_until_parked();
    capture(cx, window, out, "chat-reveal");
    settle(cx);
    chat(cx, window, |chat, window, cx| {
        chat.event(ChatEvent::Close, window, cx)
    });
    sql(
        runtime,
        "DELETE FROM app_settings WHERE id IN ('current_stt_provider', 'current_stt_model')",
    );
}

fn wheel(
    cx: &mut HeadlessAppContext,
    window: WindowHandle<ApplicationView>,
    at: (f32, f32),
    y: f32,
) {
    input(
        cx,
        window,
        [PlatformInput::Scroll(ScrollEvent {
            position: point(px(at.0), px(at.1)),
            delta: ScrollDelta::Pixels(point(px(0.), px(y))),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Moved,
            source: ScrollSource::Pointer,
        })],
    );
}

struct StandInVoice;

impl desktop_gpui::chat::voice::VoiceInput for StandInVoice {
    fn start(
        &self,
    ) -> (
        Box<dyn desktop_gpui::chat::voice::VoiceRecording>,
        futures::future::BoxFuture<'static, desktop_runtime::Result<()>>,
    ) {
        (Box::new(StandInVoice), Box::pin(async { Ok(()) }))
    }
}

impl desktop_gpui::chat::voice::VoiceRecording for StandInVoice {
    fn stop(
        self: Box<Self>,
    ) -> futures::future::BoxFuture<'static, desktop_runtime::Result<String>> {
        Box::pin(async { Ok("and the release dates".into()) })
    }
}

/// Runs a statement through the executor, so reactive watches see the change.
/// Runs a multi-statement fixture script.
fn script(runtime: &RuntimeHandle, script: &'static str) {
    let reply = runtime
        .submit(move |services| async move {
            sqlx::raw_sql(sqlx::AssertSqlSafe(script))
                .execute(services.db.pool())
                .await
                .map_err(|error| ServiceError::Failed(error.to_string().into()))?;
            Ok(())
        })
        .unwrap();
    futures::executor::block_on(reply.receive()).unwrap();
}

fn sql(runtime: &RuntimeHandle, statement: &'static str) {
    let reply = runtime
        .submit(move |services| async move {
            services
                .executor
                .execute(statement.into(), vec![])
                .await
                .map_err(|error| ServiceError::Failed(error.to_string().into()))?;
            Ok(())
        })
        .unwrap();
    futures::executor::block_on(reply.receive()).unwrap();
}

/// Types text through the focused element's input handler, as an input method would.
fn write(cx: &mut HeadlessAppContext, window: WindowHandle<ApplicationView>, text: &str) {
    let window: AnyWindowHandle = window.into();
    for character in text.chars() {
        let keystroke = gpui::Keystroke {
            modifiers: Modifiers::default(),
            key: character.to_lowercase().to_string(),
            key_char: Some(character.to_string()),
        };
        cx.update_window(window, |_, window, cx| {
            window.draw(cx).clear(cx);
            window.dispatch_keystroke(keystroke, cx);
        })
        .unwrap();
        cx.run_until_parked();
    }
    settle(cx);
}

fn drag(
    cx: &mut HeadlessAppContext,
    window: WindowHandle<ApplicationView>,
    from: (f32, f32),
    to: (f32, f32),
) {
    let (from, to) = (point(px(from.0), px(from.1)), point(px(to.0), px(to.1)));
    input(
        cx,
        window,
        [
            PlatformInput::MouseMove(MouseMoveEvent {
                position: from,
                pressed_button: None,
                modifiers: Modifiers::default(),
            }),
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: from,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            PlatformInput::MouseMove(MouseMoveEvent {
                position: to,
                pressed_button: Some(MouseButton::Left),
                modifiers: Modifiers::default(),
            }),
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position: to,
                modifiers: Modifiers::default(),
                click_count: 1,
            }),
        ],
    );
}

fn file_drop(
    cx: &mut HeadlessAppContext,
    window: WindowHandle<ApplicationView>,
    at: (f32, f32),
    paths: Vec<PathBuf>,
) {
    let position = point(px(at.0), px(at.1));
    input(
        cx,
        window,
        [
            PlatformInput::FileDrop(gpui::FileDropEvent::Entered {
                position,
                paths: gpui::ExternalPaths(paths.into()),
            }),
            PlatformInput::FileDrop(gpui::FileDropEvent::Pending { position }),
            PlatformInput::FileDrop(gpui::FileDropEvent::Submit { position }),
        ],
    );
}

fn chat(
    cx: &mut HeadlessAppContext,
    window: WindowHandle<ApplicationView>,
    action: impl FnOnce(&mut ChatView, &mut gpui::Window, &mut gpui::Context<ChatView>),
) {
    cx.update(|cx| {
        window
            .update(cx, |root, window, cx| {
                let chat = root.workspace().read(cx).chat().clone();
                chat.update(cx, |chat, cx| action(chat, window, cx))
            })
            .unwrap()
    });
    settle(cx);
}

fn seed(runtime: &RuntimeHandle, out: &std::path::Path) {
    let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/screens");
    let mut files = std::fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "sql"))
        .collect::<Vec<_>>();
    files.sort();
    let scripts = files
        .iter()
        .map(|path| std::fs::read_to_string(path).unwrap())
        .collect::<Vec<_>>();
    let copy = out.join("library.sqlite");
    let _ = std::fs::remove_file(&copy);
    let copy = copy.to_string_lossy().into_owned();
    let reply = runtime
        .submit(move |services| async move {
            let failed = |error: sqlx::Error| ServiceError::Failed(error.to_string().into());
            for script in scripts {
                sqlx::raw_sql(sqlx::AssertSqlSafe(script))
                    .execute(services.db.pool())
                    .await
                    .map_err(failed)?;
            }
            sqlx::query("VACUUM INTO ?")
                .bind(copy)
                .execute(services.db.pool())
                .await
                .map_err(failed)?;
            Ok(())
        })
        .unwrap();
    futures::executor::block_on(reply.receive()).unwrap();
}

fn open(cx: &mut HeadlessAppContext, window: WindowHandle<ApplicationView>, route: Route) {
    // Settings is a pane over the workspace that only its back arrow closes; another route
    // underneath would stay hidden.
    let current = cx.update(|cx| {
        window
            .update(cx, |root, _, cx| root.workspace().read(cx).current_route())
            .unwrap()
    });
    if matches!(current, Route::Settings(_)) && !matches!(route, Route::Settings(_)) {
        click(cx, window, 94., 28.);
    }
    cx.update(|cx| {
        window
            .update(cx, |root, _, cx| {
                root.workspace()
                    .clone()
                    .update(cx, |workspace, cx| workspace.open_route(route, false, cx))
            })
            .unwrap()
    });
    settle(cx);
}

fn capture(
    cx: &mut HeadlessAppContext,
    window: WindowHandle<ApplicationView>,
    out: &std::path::Path,
    name: &str,
) {
    let window: AnyWindowHandle = window.into();
    // Captures read the last rendered scene, so draw the current state first.
    cx.update_window(window, |_, window, cx| window.draw(cx).clear(cx))
        .unwrap();
    let image = cx.capture_screenshot(window).unwrap();
    let path = out.join(format!("{name}.png"));
    image.save(&path).unwrap();
    println!("{}", path.display());
}

fn pointer(cx: &mut HeadlessAppContext, window: WindowHandle<ApplicationView>, x: f32, y: f32) {
    input(
        cx,
        window,
        [PlatformInput::MouseMove(MouseMoveEvent {
            position: point(px(x), px(y)),
            pressed_button: None,
            modifiers: Modifiers::default(),
        })],
    );
}

/// Scrolls the sidebar timeline; negative deltas move the content up.
/// Scrolls Home's meetings list.
fn scroll(cx: &mut HeadlessAppContext, window: WindowHandle<ApplicationView>, y: f32) {
    input(
        cx,
        window,
        [PlatformInput::Scroll(ScrollEvent {
            position: point(px(HOME_ROW_X), px(600.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(y))),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Moved,
            source: ScrollSource::Pointer,
        })],
    );
}

fn click(cx: &mut HeadlessAppContext, window: WindowHandle<ApplicationView>, x: f32, y: f32) {
    let position = point(px(x), px(y));
    input(
        cx,
        window,
        [
            PlatformInput::MouseMove(MouseMoveEvent {
                position,
                pressed_button: None,
                modifiers: Modifiers::default(),
            }),
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position,
                modifiers: Modifiers::default(),
                click_count: 1,
            }),
        ],
    );
}

/// Dispatches pointer input against the last drawn frame's hitboxes.
/// Types keystrokes (`Keystroke::parse` syntax) through the focused view's input handler.
fn type_text(
    cx: &mut HeadlessAppContext,
    window: WindowHandle<ApplicationView>,
    keys: &[&'static str],
) {
    let window: AnyWindowHandle = window.into();
    for key in keys {
        cx.update_window(window, |_, window, cx| {
            window.draw(cx).clear(cx);
            window.dispatch_keystroke(gpui::Keystroke::parse(key).unwrap(), cx);
        })
        .unwrap();
        cx.run_until_parked();
    }
    settle(cx);
}

fn input<const N: usize>(
    cx: &mut HeadlessAppContext,
    window: WindowHandle<ApplicationView>,
    events: [PlatformInput; N],
) {
    let window: AnyWindowHandle = window.into();
    for event in events {
        cx.update_window(window, |_, window, cx| {
            window.draw(cx).clear(cx);
            window.dispatch_event(event, cx);
        })
        .unwrap();
        cx.run_until_parked();
    }
    settle(cx);
}

/// Lets runtime replies and simulated timers land before a frame is captured.
fn settle(cx: &mut HeadlessAppContext) {
    for _ in 0..40 {
        cx.advance_clock(Duration::from_millis(50));
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Standalone note windows, and a note's version history (`165-versions.sql`). Note windows open from the workspace's own request; captures and
/// clicks address them by handle.
fn note_windows(
    cx: &mut HeadlessAppContext,
    window: WindowHandle<ApplicationView>,
    out: &std::path::Path,
) {
    open(cx, window, Route::Session(SessionId("s-offsite".into())));
    click(cx, window, NOTE_MORE.0, NOTE_MORE.1);
    capture(cx, window, out, "note-menu-history");
    click(cx, window, 930., 97.);
    capture(cx, window, out, "version-history");
    type_text(cx, window, &["escape"]);
    let open_window = |cx: &mut HeadlessAppContext, id: &str| {
        let before = cx.update(|cx| cx.windows());
        let id = SessionId(id.into());
        cx.update(|cx| {
            window
                .update(cx, |root, _, cx| {
                    root.workspace().update(cx, |_, cx| {
                        cx.emit(desktop_gpui::workspace::WorkspaceAction::OpenNoteWindow(id))
                    })
                })
                .unwrap()
        });
        settle(cx);
        cx.update(|cx| cx.windows())
            .into_iter()
            .find(|candidate| !before.contains(candidate))
            .expect("the note opens in a new window")
    };
    let note = open_window(cx, "s-sync");
    shoot(cx, note, out, "note-window");
    press(cx, note, 697., 24.);
    shoot(cx, note, out, "note-window-menu");
    // The first click outside only closes the menu.
    press(cx, note, 360., 600.);
    press(cx, note, 360., 790.);
    shoot(cx, note, out, "note-window-chat");
    press(cx, note, 654., 592.);
    shoot(cx, note, out, "note-window-chat-right");
    cx.update_window(note, |_, window, _| window.remove_window())
        .unwrap();
    settle(cx);
}

fn shoot(cx: &mut HeadlessAppContext, window: AnyWindowHandle, out: &std::path::Path, name: &str) {
    // The test platform's resize skips the resize callback, so a widened note window would
    // lay out at its old width and capture a black band.
    cx.update_window(window, |_, window, cx| {
        window.bounds_changed(cx);
        window.draw(cx).clear(cx)
    })
    .unwrap();
    let image = cx.capture_screenshot(window).unwrap();
    let path = out.join(format!("{name}.png"));
    image.save(&path).unwrap();
    println!("{}", path.display());
}

fn press(cx: &mut HeadlessAppContext, window: AnyWindowHandle, x: f32, y: f32) {
    let position = point(px(x), px(y));
    for event in [
        PlatformInput::MouseMove(MouseMoveEvent {
            position,
            pressed_button: None,
            modifiers: Modifiers::default(),
        }),
        PlatformInput::MouseDown(MouseDownEvent {
            button: MouseButton::Left,
            position,
            modifiers: Modifiers::default(),
            click_count: 1,
            first_mouse: false,
        }),
        PlatformInput::MouseUp(MouseUpEvent {
            button: MouseButton::Left,
            position,
            modifiers: Modifiers::default(),
            click_count: 1,
        }),
    ] {
        cx.update_window(window, |_, window, cx| {
            window.draw(cx).clear(cx);
            window.dispatch_event(event, cx);
        })
        .unwrap();
        cx.run_until_parked();
    }
    settle(cx);
}

/// Cmd+K before and after content search answers, the notes list's delete, a note waiting
/// offline, Invite with nobody met yet, and Account's About you.
fn notes_ui(
    cx: &mut HeadlessAppContext,
    window: WindowHandle<ApplicationView>,
    runtime: &RuntimeHandle,
    out: &std::path::Path,
) {
    if let Ok(reply) = runtime.sync_search() {
        let _ = futures::executor::block_on(reply.receive());
    }
    open(cx, window, Route::Empty);
    type_text(cx, window, &["cmd-k"]);
    // Typed without settling, so the content search has not answered yet.
    let any: AnyWindowHandle = window.into();
    for key in ["b", "l", "o", "c", "k", "e", "r", "s"] {
        cx.update_window(any, |_, window, cx| {
            window.dispatch_keystroke(gpui::Keystroke::parse(key).unwrap(), cx);
        })
        .unwrap();
        cx.run_until_parked();
    }
    capture(cx, window, out, "search-pending");
    settle(cx);
    capture(cx, window, out, "search-content");
    type_text(cx, window, &["escape"]);
    open(cx, window, Route::Empty);
    right_click(cx, window, HOME_ROW_X, HOME_STANDUP);
    capture(cx, window, out, "notes-menu");
    pointer(
        cx,
        window,
        HOME_ROW_X + 60.,
        HOME_STANDUP + NOTE_MENU_DELETE,
    );
    capture(cx, window, out, "notes-menu-delete-hover");
    click(
        cx,
        window,
        HOME_ROW_X + 60.,
        HOME_STANDUP + NOTE_MENU_DELETE,
    );
    capture(cx, window, out, "delete-confirm");
    type_text(cx, window, &["escape"]);
    cx.update(|cx| desktop_gpui::application::preview_offline(SessionId("s-vendor".into()), cx));
    open(cx, window, Route::Session(SessionId("s-vendor".into())));
    capture(cx, window, out, "note-offline");
    script(runtime, "UPDATE events SET participants_json = NULL;");
    open(cx, window, Route::Empty);
    cx.update_window(window.into(), |root, window, cx| {
        let root = root.downcast::<ApplicationView>().unwrap();
        root.read(cx)
            .workspace()
            .clone()
            .update(cx, |ws, cx| ws.open_invite(window, cx));
    })
    .unwrap();
    settle(cx);
    capture(cx, window, out, "invite-empty");
    type_text(cx, window, &["escape"]);
    open(cx, window, Route::Settings("account".into()));
    scroll(cx, window, -400.);
    capture(cx, window, out, "account-about-you");
}

/// The notes list's right-click menu: Delete note's row, below the click.
const NOTE_MENU_DELETE: f32 = 79.;

/// A solo event's popover, the Show only meetings switch, and a note with a sleep gap.
fn calendar_sleep(
    cx: &mut HeadlessAppContext,
    window: WindowHandle<ApplicationView>,
    runtime: &RuntimeHandle,
    out: &std::path::Path,
) {
    script(
        runtime,
        "INSERT INTO events (id, calendar_id, title, started_at, ended_at, is_all_day, description, provider) VALUES
           ('evt-flight', 'cal-work', 'Flight to Lisbon',
             strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '+2 days', 'start of day', '+9 hours'),
             strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '+2 days', 'start of day', '+12 hours'), 0,
             'Booking ref K7Q2LM. Check in at https://checkin.example-air.com/manage-booking/K7Q2LM?lastName=Rivera&lang=en before you leave.',
             'apple');
         INSERT INTO app_settings (id, value_json) VALUES ('calendar_meetings_only', 'false');",
    );
    open(cx, window, Route::Calendar);
    let flight = (chrono::Utc::now().date_naive() + chrono::Days::new(2))
        .and_hms_opt(9, 0, 0)
        .unwrap()
        .and_utc()
        .with_timezone(&chrono::Local)
        .date_naive();
    if let Some(cell) = calendar_cell(flight) {
        // The second chip; a seeded event starts earlier that day.
        click(cx, window, cell.0 + 46., cell.1 + 62.);
        capture(cx, window, out, "calendar-popover");
        type_text(cx, window, &["escape"]);
    }
    // Back to the default: the switch on, the flight hidden.
    script(
        runtime,
        "DELETE FROM app_settings WHERE id = 'calendar_meetings_only';",
    );
    open(cx, window, Route::Empty);
    open(cx, window, Route::Calendar);
    capture(cx, window, out, "calendar-meetings-only");
    let local = |hour, minute| {
        chrono::Local::now()
            .date_naive()
            .and_hms_opt(hour, minute, 0)
            .unwrap()
            .and_local_timezone(chrono::Local)
            .unwrap()
            .to_utc()
    };
    let reply = desktop_gpui::meeting::automation::record_sleep_gap(
        runtime,
        SessionId("s-sync".into()),
        local(18, 42),
        local(18, 47),
    )
    .unwrap();
    futures::executor::block_on(reply.receive()).unwrap();
    open(cx, window, Route::Session(SessionId("s-sync".into())));
    capture(cx, window, out, "note-sleep");
    let reply = desktop_gpui::meeting::automation::record_pause_gap(
        runtime,
        SessionId("s-sync".into()),
        local(19, 0),
        local(19, 5),
    )
    .unwrap();
    futures::executor::block_on(reply.receive()).unwrap();
    open(cx, window, Route::Empty);
    open(cx, window, Route::Session(SessionId("s-sync".into())));
    capture(cx, window, out, "note-pause");
}
